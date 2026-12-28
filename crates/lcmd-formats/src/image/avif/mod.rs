//! AVIF: the container is read here, the AV1 data by libdav1d.
//!
//! libdav1d is C code in our process. It gets the size that the container gives
//! as the limit for a frame, few threads, and never more than [`MAX_FRAMES`]
//! frames in one go (a picture has one; thousands of hidden ones would keep it
//! busy for hours without a way to stop it).

mod container;
mod obu;

use dav1d::pixel::{ColorPrimaries, MatrixCoefficients, TransferCharacteristic, YUVRange};
use dav1d::{Decoder, PixelLayout, PlanarImageComponent, Settings};

use self::container::{Container, Nclx, Property};
use super::colour::{Colour, Converter, Primaries, Transfer};
use super::scale::Turn;
use super::{Control, Decoded, MAX_PIXELS, PictureError, RgbaPicture, check_size, turn};

type Frame = dav1d::Picture;

/// Frames in the data of one picture: progressive ones have up to four layers.
const MAX_FRAMES: usize = 8;
const MAX_THREADS: usize = 4;

pub(super) fn decode(bytes: &[u8], control: &Control) -> Result<Decoded, PictureError> {
    let container = Container::read(bytes)?;
    let primary = container.primary();
    let layout = Layout::of(&container, primary)?;
    check_size(u64::from(layout.width), u64::from(layout.height))?;
    let alpha = container
        .alpha_of(primary)
        .map(|alpha| Layout::of(&container, alpha))
        .transpose()?;
    if let Some(alpha) = &alpha
        && (alpha.width, alpha.height) != (layout.width, layout.height)
    {
        return Err(PictureError::Damaged);
    }
    // What is decoded counts, which can be more than what is shown of it.
    let (width, height) = [Some(&layout), alpha.as_ref()]
        .into_iter()
        .flatten()
        .map(Layout::decoded_size)
        .max_by_key(|(width, height)| width * height)
        .unwrap_or_default();
    let large = turn(width, height);
    let nclx = container
        .properties(primary)
        .find_map(|property| match property {
            Property::Colour(nclx) => Some(*nclx),
            _ => None,
        });
    let mut picture = RgbaPicture::new(layout.width, layout.height)?;
    layout.each_tile(&container, control, |frame, x, y| {
        draw_colour(&mut picture, frame, nclx, x, y)
    })?;
    if let Some(alpha_layout) = alpha {
        alpha_layout.each_tile(&container, control, |frame, x, y| {
            draw_alpha(&mut picture, frame, x, y);
            Ok(())
        })?;
        if container.is_premultiplied(primary) {
            unpremultiply(&mut picture);
        }
    }
    let turns = container
        .properties(primary)
        .filter_map(|property| match property {
            Property::Rotation(1) => Some(Turn::Left),
            Property::Rotation(2) => Some(Turn::Half),
            Property::Rotation(3) => Some(Turn::Right),
            Property::Mirror(0) => Some(Turn::TopBottom),
            Property::Mirror(_) => Some(Turn::LeftRight),
            _ => None,
        })
        // More than a turn and a mirroring makes no sense and costs time.
        .take(2)
        .collect();
    let has_own_orientation = container
        .properties(primary)
        .any(|property| matches!(property, Property::Rotation(_) | Property::Mirror(_)));
    Ok(Decoded {
        picture,
        turns,
        has_own_orientation,
        _large: large,
    })
}

/// The tiles of an item, one for a plain picture.
struct Layout {
    width: u32,
    height: u32,
    columns: u32,
    /// The size that the container gives for each tile.
    tile: (u32, u32),
    tiles: Vec<u32>,
}

impl Layout {
    fn of(container: &Container<'_>, id: u32) -> Result<Self, PictureError> {
        let size = container
            .properties(id)
            .find_map(|property| match property {
                Property::Size(width, height) => Some((*width, *height)),
                _ => None,
            });
        if let Some((grid, tiles)) = container.grid(id)? {
            check_size(u64::from(grid.width), u64::from(grid.height))?;
            // Together the tiles cover the picture, and none lies outside.
            let (tile_width, tile_height) = tiles
                .first()
                .and_then(|tile| {
                    container
                        .properties(*tile)
                        .find_map(|property| match property {
                            Property::Size(width, height) => Some((*width, *height)),
                            _ => None,
                        })
                })
                .ok_or(PictureError::Damaged)?;
            let fits = |tile: u32, count: u32, whole: u32| {
                let (tile, count, whole) = (u64::from(tile), u64::from(count), u64::from(whole));
                tile * count >= whole && tile * (count - 1) < whole
            };
            if !fits(tile_width, grid.columns, grid.width)
                || !fits(tile_height, grid.rows, grid.height)
            {
                return Err(PictureError::Damaged);
            }
            let layout = Self {
                width: grid.width,
                height: grid.height,
                columns: grid.columns,
                tile: (tile_width, tile_height),
                tiles: tiles.to_vec(),
            };
            // In a grid of one row or column the tiles can still reach far
            // over the other edge.
            let (width, height) = layout.decoded_size();
            check_size(width, height)?;
            return Ok(layout);
        }
        if !container.is_av1(id) {
            return Err(PictureError::Unsupported(crate::n_!(
                "the image is not stored as AV1"
            )));
        }
        let (width, height) = size.ok_or(PictureError::Damaged)?;
        Ok(Self {
            width,
            height,
            columns: 1,
            tile: (width, height),
            tiles: vec![id],
        })
    }

    /// The size of all tiles together.
    fn decoded_size(&self) -> (u64, u64) {
        let rows = self.tiles.len() as u64 / u64::from(self.columns);
        (
            u64::from(self.tile.0) * u64::from(self.columns),
            u64::from(self.tile.1) * rows,
        )
    }

    /// Decodes the tiles and hands each to `draw` with the place of its top
    /// left corner.
    fn each_tile(
        &self,
        container: &Container<'_>,
        control: &Control,
        mut draw: impl FnMut(&Frame, usize, usize) -> Result<(), PictureError>,
    ) -> Result<(), PictureError> {
        for (index, tile) in (0_u32..).zip(&self.tiles) {
            control.check()?;
            if !container.is_av1(*tile) {
                return Err(PictureError::Damaged);
            }
            let frame = decode_frame(&container.data(*tile)?, self.tile, control)?;
            if (frame.width(), frame.height()) != self.tile {
                return Err(PictureError::Damaged);
            }
            let x = u64::from(index % self.columns) * u64::from(self.tile.0);
            let y = u64::from(index / self.columns) * u64::from(self.tile.1);
            // A tile outside the picture draws nothing.
            if x < u64::from(self.width) && y < u64::from(self.height) {
                #[allow(clippy::cast_possible_truncation)] // Smaller than the picture.
                draw(&frame, x as usize, y as usize)?;
            }
        }
        Ok(())
    }
}

/// Decodes the picture in `data`. A frame with more pixels than `size`, which
/// the container gives, is refused by its header, before there is memory for it.
fn decode_frame(data: &[u8], size: (u32, u32), control: &Control) -> Result<Frame, PictureError> {
    let pixels = u64::from(size.0) * u64::from(size.1);
    // For the decoder, 0 means no limit.
    if pixels == 0 || pixels > MAX_PIXELS {
        return Err(PictureError::Damaged);
    }
    if obu::frames(data).is_none_or(|frames| frames == 0 || frames > MAX_FRAMES) {
        return Err(PictureError::Damaged);
    }
    let failed = |error: dav1d::Error| match error {
        dav1d::Error::NotEnoughMemory => PictureError::OutOfMemory,
        dav1d::Error::UnsupportedBitstream => {
            PictureError::Unsupported(crate::n_!("this kind of AV1 data is not supported"))
        }
        _ => PictureError::Damaged,
    };
    let threads =
        std::thread::available_parallelism().map_or(1, |count| count.get().min(MAX_THREADS));
    let mut settings = Settings::new();
    settings.set_n_threads(u32::try_from(threads).unwrap_or(1));
    settings.set_max_frame_delay(1);
    settings.set_frame_size_limit(u32::try_from(pixels).map_err(|_| PictureError::Damaged)?);
    // Of a progressive picture, the best layer only.
    settings.set_all_layers(false);
    let mut decoder = Decoder::with_settings(&settings).map_err(failed)?;
    let mut waiting = match decoder.send_data(data.to_vec(), None, None, None) {
        Ok(()) => false,
        Err(dav1d::Error::Again) => true,
        Err(error) => return Err(failed(error)),
    };
    for _ in 0..=2 * MAX_FRAMES {
        control.check()?;
        match decoder.get_picture() {
            Ok(frame) => return Ok(frame),
            Err(dav1d::Error::Again) if waiting => {
                waiting = match decoder.send_pending_data() {
                    Ok(()) => false,
                    Err(dav1d::Error::Again) => true,
                    Err(error) => return Err(failed(error)),
                };
            }
            // Asked again without new data it gives out what it still holds.
            Err(dav1d::Error::Again) => {}
            Err(error) => return Err(failed(error)),
        }
    }
    Err(PictureError::Damaged)
}

/// One row of a plane as 16-bit numbers, whatever the depth.
fn read_row(
    frame: &Frame,
    plane: &[u8],
    component: PlanarImageComponent,
    y: usize,
    row: &mut [u16],
) {
    let start = y * frame.stride(component) as usize;
    let bytes = plane.get(start..).unwrap_or_default();
    if frame.bit_depth() == 8 {
        for (value, byte) in row.iter_mut().zip(bytes) {
            *value = u16::from(*byte);
        }
    } else {
        for (value, bytes) in row.iter_mut().zip(bytes.as_chunks::<2>().0.iter()) {
            *value = u16::from_ne_bytes([bytes[0], bytes[1]]);
        }
    }
}

/// How stored numbers map to 0 to 1 (light) and -0.5 to 0.5 (colour).
struct Scale {
    light_zero: f32,
    light: f32,
    colour_zero: f32,
    colour: f32,
}

impl Scale {
    fn new(bits: usize, full_range: bool) -> Self {
        // 8, 10 or 12 bits.
        let unit = f32::from(1_u16 << (bits.clamp(8, 12) - 8));
        let most = 256.0 * unit - 1.0;
        let (light_zero, light, colour) = if full_range {
            (0.0, most, most)
        } else {
            (16.0 * unit, 219.0 * unit, 224.0 * unit)
        };
        Self {
            light_zero,
            light: 1.0 / light,
            colour_zero: 128.0 * unit,
            colour: 1.0 / colour,
        }
    }
}

/// The colour description: of the file when it has one, else of the AV1 data.
fn description(frame: &Frame, nclx: Option<Nclx>) -> Nclx {
    nclx.unwrap_or_else(|| Nclx {
        primaries: match frame.color_primaries() {
            ColorPrimaries::BT2020 => 9,
            ColorPrimaries::P3DCI => 11,
            ColorPrimaries::P3Display => 12,
            _ => 1,
        },
        transfer: match frame.transfer_characteristic() {
            TransferCharacteristic::Linear => 8,
            TransferCharacteristic::PerceptualQuantizer => 16,
            TransferCharacteristic::HybridLogGamma => 18,
            _ => 13,
        },
        matrix: match frame.matrix_coefficients() {
            MatrixCoefficients::Identity => 0,
            MatrixCoefficients::BT709 => 1,
            MatrixCoefficients::YCgCo => 8,
            MatrixCoefficients::BT2020NonConstantLuminance
            | MatrixCoefficients::BT2020ConstantLuminance => 9,
            _ => 6,
        },
        full_range: frame.color_range() == YUVRange::Full,
    })
}

enum Matrix {
    /// The planes are green, blue and red.
    Identity,
    YCgCo,
    /// The shares of red and blue in the light.
    Weights(f32, f32),
}

impl Matrix {
    /// Red, green and blue from light and the two colour differences.
    fn rgb(&self, light: f32, u: f32, v: f32) -> [f32; 3] {
        match self {
            Self::Identity => [v, light, u],
            Self::YCgCo => [light - u + v, light + u, light - u - v],
            Self::Weights(red, blue) => {
                let green = 1.0 - red - blue;
                let (more_red, more_blue) = (2.0 * (1.0 - red) * v, 2.0 * (1.0 - blue) * u);
                [
                    light + more_red,
                    light - (red * more_red + blue * more_blue) / green,
                    light + more_blue,
                ]
            }
        }
    }
}

/// The two rows (or columns) of halved chroma that a pixel lies between: the
/// nearer one counts three times as much.
fn neighbours(at: usize, halved: bool, count: usize) -> (usize, usize) {
    if !halved {
        return (at, at);
    }
    let near = at / 2;
    let far = if at.is_multiple_of(2) {
        near.saturating_sub(1)
    } else {
        near + 1
    };
    (near.min(count - 1), far.min(count - 1))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Clamped to 0..=255.
fn draw_colour(
    picture: &mut RgbaPicture,
    frame: &Frame,
    nclx: Option<Nclx>,
    left: usize,
    top: usize,
) -> Result<(), PictureError> {
    let nclx = description(frame, nclx);
    let bits = frame
        .bits_per_component()
        .map_or(frame.bit_depth(), |bits| bits.0);
    let scale = Scale::new(bits, nclx.full_range);
    let matrix = match nclx.matrix {
        0 => Matrix::Identity,
        1 => Matrix::Weights(0.2126, 0.0722),
        4 => Matrix::Weights(0.30, 0.11),
        7 => Matrix::Weights(0.212, 0.087),
        8 => Matrix::YCgCo,
        9 | 10 => Matrix::Weights(0.2627, 0.0593),
        2 | 5 | 6 => Matrix::Weights(0.299, 0.114),
        _ => {
            return Err(PictureError::Unsupported(crate::n_!(
                "this kind of AV1 data is not supported"
            )));
        }
    };
    let converter = Converter::new(Colour {
        primaries: match nclx.primaries {
            9 => Primaries::Bt2020,
            11 | 12 => Primaries::P3,
            _ => Primaries::Srgb,
        },
        transfer: match nclx.transfer {
            8 => Transfer::Linear,
            16 => Transfer::Pq,
            18 => Transfer::Hlg,
            _ => Transfer::Srgb,
        },
    });
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let (grey, halved_x, halved_y) = match frame.pixel_layout() {
        PixelLayout::I400 => (true, false, false),
        PixelLayout::I420 => (false, true, true),
        PixelLayout::I422 => (false, true, false),
        PixelLayout::I444 => (false, false, false),
    };
    if matches!(matrix, Matrix::Identity) && (grey || halved_x) {
        return Err(PictureError::Damaged);
    }
    let halve = |side: usize, halved: bool| if halved { side.div_ceil(2) } else { side };
    let (chroma_width, chroma_height) = (halve(width, halved_x), halve(height, halved_y));
    let planes = [
        frame.plane(PlanarImageComponent::Y),
        frame.plane(PlanarImageComponent::U),
        frame.plane(PlanarImageComponent::V),
    ];
    let mut light = vec![0; width];
    let mut near = [vec![0; chroma_width], vec![0; chroma_width]];
    let mut far = near.clone();
    let columns = width.min(picture.width as usize - left);
    let rows = height.min(picture.height as usize - top);
    let stride = picture.stride();
    for y in 0..rows {
        read_row(frame, &planes[0], PlanarImageComponent::Y, y, &mut light);
        if !grey {
            let (near_y, far_y) = neighbours(y, halved_y, chroma_height);
            for (index, component) in [PlanarImageComponent::U, PlanarImageComponent::V]
                .into_iter()
                .enumerate()
            {
                read_row(
                    frame,
                    &planes[index + 1],
                    component,
                    near_y,
                    &mut near[index],
                );
                read_row(frame, &planes[index + 1], component, far_y, &mut far[index]);
            }
        }
        let start = (top + y) * stride + left * 4;
        let row = &mut picture.pixels[start..start + columns * 4];
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let y = (f32::from(light[x]) - scale.light_zero) * scale.light;
            let rgb = if grey {
                [y; 3]
            } else {
                let (near_x, far_x) = neighbours(x, halved_x, chroma_width);
                let chroma = |index: usize| {
                    let (near, far) = (&near[index], &far[index]);
                    let sum = 9 * u32::from(near[near_x])
                        + 3 * (u32::from(near[far_x]) + u32::from(far[near_x]))
                        + u32::from(far[far_x]);
                    sum as f32 / 16.0
                };
                let (u, v) = (chroma(0), chroma(1));
                if matches!(matrix, Matrix::Identity) {
                    let light = |value: f32| (value - scale.light_zero) * scale.light;
                    matrix.rgb(y, light(u), light(v))
                } else {
                    let colour = |value: f32| (value - scale.colour_zero) * scale.colour;
                    matrix.rgb(y, colour(u), colour(v))
                }
            };
            let rgb = match &converter {
                Some(converter) => converter.convert(rgb),
                None => rgb.map(|value| (value * 255.0 + 0.5).clamp(0.0, 255.0) as u8),
            };
            pixel.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    Ok(())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Clamped to 0..=255.
fn draw_alpha(picture: &mut RgbaPicture, frame: &Frame, left: usize, top: usize) {
    let bits = frame
        .bits_per_component()
        .map_or(frame.bit_depth(), |bits| bits.0);
    let scale = Scale::new(bits, frame.color_range() == YUVRange::Full);
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let plane = frame.plane(PlanarImageComponent::Y);
    let mut light = vec![0; width];
    let columns = width.min(picture.width as usize - left);
    let rows = height.min(picture.height as usize - top);
    let stride = picture.stride();
    for y in 0..rows {
        read_row(frame, &plane, PlanarImageComponent::Y, y, &mut light);
        let start = (top + y) * stride + left * 4;
        let row = &mut picture.pixels[start..start + columns * 4];
        for (pixel, value) in row.as_chunks_mut::<4>().0.iter_mut().zip(&light) {
            let alpha = (f32::from(*value) - scale.light_zero) * scale.light;
            pixel[3] = (alpha * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
}

fn unpremultiply(picture: &mut RgbaPicture) {
    for pixel in picture.pixels.as_chunks_mut::<4>().0.iter_mut() {
        let alpha = u32::from(pixel[3]);
        for colour in &mut pixel[..3] {
            let whole = (u32::from(*colour) * 255 + alpha / 2)
                .checked_div(alpha)
                .unwrap_or(0);
            *colour = u8::try_from(whole).unwrap_or(255);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: &[u8] = include_bytes!("../../../tests/fixtures/image/8bit-444.avif");
    const GRID: &[u8] = include_bytes!("../../../tests/fixtures/image/grid.avif");

    fn control() -> Control {
        Control {
            cancel: lcmd_vfs::CancelToken::default(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
        }
    }

    /// `file` with every size property of `from` changed to `to`.
    fn resized(file: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
        let property = |(width, height): (u32, u32)| {
            [
                b"ispe\0\0\0\0".as_slice(),
                &width.to_be_bytes(),
                &height.to_be_bytes(),
            ]
            .concat()
        };
        let (from, to) = (property(from), property(to));
        let mut file = file.to_vec();
        let mut found = false;
        for at in 0..file.len() - from.len() {
            if file[at..].starts_with(&from) {
                file[at..at + to.len()].copy_from_slice(&to);
                found = true;
            }
        }
        assert!(found, "the size is in the fixture");
        file
    }

    /// The first tile, decoded with the limit that the file gives.
    fn first_frame(file: &[u8]) -> Result<(u32, u32), PictureError> {
        let container = Container::read(file)?;
        let layout = Layout::of(&container, container.primary())?;
        let data = container.data(layout.tiles[0])?;
        decode_frame(&data, layout.tile, &control()).map(|frame| (frame.width(), frame.height()))
    }

    /// The limit comes from the container: the decoder itself refuses a larger
    /// frame, before it has memory for it.
    #[test]
    fn a_frame_larger_than_the_container_says_is_not_decoded() {
        assert_eq!(first_frame(PLAIN), Ok((64, 48)));
        assert_eq!(first_frame(GRID), Ok((64, 64)));
        // One row less is enough.
        let plain = resized(PLAIN, (64, 48), (64, 47));
        assert_eq!(first_frame(&plain), Err(PictureError::Damaged));
        assert!(decode(&plain, &control()).is_err());
        // Two tiles of 64 by 63 for a picture of 128 by 63.
        let mut grid = resized(GRID, (64, 64), (64, 63));
        let size = [0, 0, 0, 1, 0, 128, 0, 64];
        let at = grid.windows(8).position(|bytes| bytes == size).unwrap();
        grid[at + 7] = 63;
        assert_eq!(first_frame(&grid), Err(PictureError::Damaged));
        assert!(decode(&grid, &control()).is_err());
    }

    /// As many pixels as the container says, in another shape.
    #[test]
    fn a_frame_of_another_shape_is_damaged() {
        let plain = resized(PLAIN, (64, 48), (48, 64));
        assert_eq!(first_frame(&plain), Ok((64, 48)));
        assert!(matches!(
            decode(&plain, &control()),
            Err(PictureError::Damaged)
        ));
    }

    /// In a grid of one row, tiles that reach far below the picture.
    #[test]
    fn tiles_far_larger_than_the_picture_are_refused() {
        let grid = resized(GRID, (64, 64), (64, 1 << 24));
        assert!(matches!(
            decode(&grid, &control()),
            Err(PictureError::TooLarge { .. })
        ));
        let none = resized(PLAIN, (64, 48), (0, 48));
        assert!(decode(&none, &control()).is_err());
    }
}
