//! JPEG XL, by the `jxl` crate (jxl-rs of the libjxl project).
//!
//! The decoder keeps the picture in its own buffers (two or four bytes a
//! sample) until a group of 256 by 256 pixels is complete; its `sample_limit`
//! refuses larger pictures and frames before they are allocated.

use std::io::{self, IoSliceMut};

use jxl::api::{
    AlphaMode, Endianness, Event, JxlBitstreamInput, JxlColorEncoding, JxlColorProfile,
    JxlColorType, JxlDataFormat, JxlDecoder, JxlDecoderOptions, JxlOutputBuffer, JxlParallelRunner,
    JxlParallelRunnerFun, JxlPixelFormat, JxlPrimaries, JxlTransferFunction, ProfileLevel,
};

use super::colour::{Colour, Converter, Primaries, Transfer};
use super::{Control, Decoded, MAX_PIXELS, PictureError, RgbaPicture, check_size, turn, zeroed};

/// Colour, alpha and a few further channels of the largest picture.
#[allow(clippy::cast_possible_truncation)] // 500 million fits in 32 bits.
const MAX_SAMPLES: usize = MAX_PIXELS as usize * 5;

/// The file in memory; reading fails once the picture is not wanted any more.
struct Source<'a> {
    bytes: &'a [u8],
    control: &'a Control,
}

impl JxlBitstreamInput for Source<'_> {
    fn available_bytes(&mut self) -> Result<usize, io::Error> {
        self.bytes.available_bytes()
    }

    fn read(&mut self, buffers: &mut [IoSliceMut]) -> Result<usize, io::Error> {
        self.control.check().map_err(io::Error::other)?;
        JxlBitstreamInput::read(&mut self.bytes, buffers)
    }

    fn skip(&mut self, bytes: usize) -> Result<usize, io::Error> {
        self.bytes.skip(bytes)
    }
}

/// Runs the steps of the decoder one after the other in this thread, and stops
/// between two of them.
struct Steps<'a>(&'a Control);

impl JxlParallelRunner for Steps<'_> {
    fn run(&mut self, steps: usize, step: &JxlParallelRunnerFun<'_>) -> jxl::error::Result<()> {
        for index in 0..steps {
            self.0.check().map_err(io::Error::other)?;
            step(index)?;
        }
        Ok(())
    }

    fn num_threads(&self) -> usize {
        1
    }

    fn run_ordered(
        &mut self,
        steps: usize,
        _max_threads: Option<usize>,
        step: &JxlParallelRunnerFun<'_>,
    ) -> jxl::error::Result<()> {
        self.run(steps, step)
    }
}

fn colour_of(profile: Option<&JxlColorProfile>) -> Colour {
    let (primaries, transfer) = match profile {
        Some(JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
            primaries,
            transfer_function,
            ..
        })) => (
            match primaries {
                JxlPrimaries::BT2100 => Primaries::Bt2020,
                JxlPrimaries::P3 => Primaries::P3,
                JxlPrimaries::SRGB | JxlPrimaries::Chromaticities { .. } => Primaries::Srgb,
            },
            Some(transfer_function),
        ),
        Some(JxlColorProfile::Simple(JxlColorEncoding::GrayscaleColorSpace {
            transfer_function,
            ..
        })) => (Primaries::Srgb, Some(transfer_function)),
        _ => (Primaries::Srgb, None),
    };
    Colour {
        primaries,
        transfer: match transfer {
            Some(JxlTransferFunction::PQ) => Transfer::Pq,
            Some(JxlTransferFunction::HLG) => Transfer::Hlg,
            Some(JxlTransferFunction::Linear) => Transfer::Linear,
            _ => Transfer::Srgb,
        },
    }
}

pub(super) fn decode(bytes: &[u8], control: &Control) -> Result<Decoded, PictureError> {
    let failed = |error: jxl::error::Error| match control.check() {
        Err(stopped) => stopped,
        Ok(()) => match error {
            jxl::error::Error::OutOfMemory(..) | jxl::error::Error::ImageOutOfMemory(..) => {
                PictureError::OutOfMemory
            }
            _ => PictureError::Damaged,
        },
    };
    let mut options = JxlDecoderOptions::default();
    options.sample_limit = Some(MAX_SAMPLES);
    options.alpha_mode = AlphaMode::Unpremultiplied;
    options.max_profile_level = ProfileLevel::Main10;
    let mut decoder = JxlDecoder::new(options);
    let mut source = Source { bytes, control };
    let mut steps = Steps(control);

    loop {
        match decoder
            .process(&mut source, None, Some(&mut steps))
            .map_err(failed)?
        {
            Event::BasicInfo => break,
            Event::NeedMoreInput { .. } | Event::Complete => return Err(PictureError::Damaged),
            Event::FrameHeader | Event::FrameComplete { .. } => {}
        }
    }
    let info = decoder.basic_info().ok_or(PictureError::Damaged)?;
    let (width, height) = info.size;
    check_size(width as u64, height as u64)?;
    let large = turn(width as u64, height as u64);
    let other_channels = info.extra_channels.len();
    let cmyk = decoder
        .embedded_color_profile()
        .is_some_and(JxlColorProfile::is_cmyk);
    if cmyk {
        return Err(PictureError::Unsupported(crate::n_!(
            "CMYK images are not supported"
        )));
    }
    // Asked for once to learn the colours that will come out, and again when
    // they need 16 bits to be converted.
    decoder
        .set_pixel_format(JxlPixelFormat::rgba8(other_channels))
        .map_err(failed)?;
    let converter = Converter::new(colour_of(decoder.output_color_profile()));
    let sample_bytes = if converter.is_some() { 2 } else { 1 };
    if converter.is_some() {
        decoder
            .set_pixel_format(JxlPixelFormat {
                color_type: JxlColorType::Rgba,
                color_data_format: Some(JxlDataFormat::U16 {
                    endianness: Endianness::native(),
                    bit_depth: 16,
                }),
                extra_channel_format: vec![None; other_channels],
            })
            .map_err(failed)?;
    }
    let (picture_width, picture_height) = (
        u32::try_from(width).map_err(|_| PictureError::OutOfMemory)?,
        u32::try_from(height).map_err(|_| PictureError::OutOfMemory)?,
    );
    let row = width * 4 * sample_bytes;
    // One byte more than needed, to start at an even address.
    let mut buffer = zeroed(row * height + sample_bytes - 1)?;
    let start = buffer.as_ptr().align_offset(sample_bytes);
    let samples = buffer
        .get_mut(start..start + row * height)
        .ok_or(PictureError::OutOfMemory)?;
    loop {
        let output = JxlOutputBuffer::new(samples, height, row);
        match decoder
            .process(&mut source, Some(&mut [output]), Some(&mut steps))
            .map_err(failed)?
        {
            Event::FrameComplete { .. } => break,
            Event::NeedMoreInput { .. } | Event::Complete => return Err(PictureError::Damaged),
            Event::BasicInfo | Event::FrameHeader => {}
        }
    }
    drop(decoder);
    let picture = if let Some(converter) = converter {
        let mut picture = RgbaPicture::new(picture_width, picture_height)?;
        let sample = |bytes: &[u8]| f32::from(u16::from_ne_bytes([bytes[0], bytes[1]])) / 65535.0;
        for (to, from) in picture
            .pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(samples.as_chunks::<8>().0.iter())
        {
            let colour = [
                sample(&from[0..2]),
                sample(&from[2..4]),
                sample(&from[4..6]),
            ];
            to[..3].copy_from_slice(&converter.convert(colour));
            to[3] = u16::from_ne_bytes([from[6], from[7]]).to_be_bytes()[0];
        }
        picture
    } else {
        RgbaPicture {
            width: picture_width,
            height: picture_height,
            pixels: buffer,
        }
    };
    Ok(Decoded {
        picture,
        turns: Vec::new(),
        has_own_orientation: true,
        _large: large,
    })
}
