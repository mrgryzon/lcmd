//! Scaling down, turning and mirroring of decoded pictures.

use super::{PictureError, RgbaPicture};

/// A turn or mirroring that a format asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Turn {
    /// A quarter turn to the left.
    Left,
    /// Half a turn.
    Half,
    /// A quarter turn to the right.
    Right,
    /// Top and bottom change places.
    TopBottom,
    /// Left and right change places.
    LeftRight,
}

/// The turns that make a picture with this Exif orientation upright; none for 1
/// and for a value that is not one.
pub(super) fn exif_turns(orientation: u8) -> &'static [Turn] {
    match orientation {
        2 => &[Turn::LeftRight],
        3 => &[Turn::Half],
        4 => &[Turn::TopBottom],
        5 => &[Turn::LeftRight, Turn::Left],
        6 => &[Turn::Right],
        7 => &[Turn::LeftRight, Turn::Right],
        8 => &[Turn::Left],
        _ => &[],
    }
}

pub(super) fn turn(source: &RgbaPicture, turn: Turn) -> Result<RgbaPicture, PictureError> {
    let (width, height) = (source.width as usize, source.height as usize);
    let (new_width, new_height) = match turn {
        Turn::Left | Turn::Right => (source.height, source.width),
        _ => (source.width, source.height),
    };
    let mut target = RgbaPicture::new(new_width, new_height)?;
    let stride = target.stride();
    for (y, row) in target.pixels.chunks_exact_mut(stride).enumerate() {
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (from_x, from_y) = match turn {
                Turn::Left => (width - 1 - y, x),
                Turn::Right => (y, height - 1 - x),
                Turn::Half => (width - 1 - x, height - 1 - y),
                Turn::TopBottom => (x, height - 1 - y),
                Turn::LeftRight => (width - 1 - x, y),
            };
            let offset = (from_y * width + from_x) * 4;
            pixel.copy_from_slice(&source.pixels[offset..offset + 4]);
        }
    }
    Ok(target)
}

/// The size with neither side longer than `edge`, never larger than before.
fn fitted(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let edge = edge.max(1);
    let longest = width.max(height);
    if longest <= edge {
        return (width, height);
    }
    let scaled = |side: u32| {
        let side = u64::from(side) * u64::from(edge) / u64::from(longest);
        u32::try_from(side).unwrap_or(edge).max(1)
    };
    (scaled(width), scaled(height))
}

/// For each new position along one side: the first old position and the share
/// that each old position from there on has in it (the shares add up to 1).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Positions within the picture.
fn shares(old: usize, new: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = old as f64 / new as f64;
    (0..new)
        .map(|index| {
            let (from, to) = (index as f64 * ratio, (index + 1) as f64 * ratio);
            let first = (from.floor() as usize).min(old - 1);
            let last = (to.ceil() as usize).clamp(first + 1, old);
            let weights = (first..last)
                .map(|at| {
                    let covered = to.min((at + 1) as f64) - from.max(at as f64);
                    (covered.max(0.0) / ratio) as f32
                })
                .collect();
            (first, weights)
        })
        .collect()
}

/// Scales `source` down so that neither side is longer than `edge`: each new
/// pixel is the average of the area it covers, weighted by alpha.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Clamped to 0..=255.
pub(super) fn fit(source: RgbaPicture, edge: u32) -> Result<RgbaPicture, PictureError> {
    let (width, height) = fitted(source.width, source.height, edge);
    if (width, height) == (source.width, source.height) {
        return Ok(source);
    }
    let columns = shares(source.width as usize, width as usize);
    let rows = shares(source.height as usize, height as usize);
    let mut target = RgbaPicture::new(width, height)?;
    let (from_stride, stride) = (source.stride(), target.stride());
    let mut sums = vec![[0_f32; 4]; width as usize];
    for (row, (first_row, row_shares)) in target.pixels.chunks_exact_mut(stride).zip(&rows) {
        sums.fill([0.0; 4]);
        for (offset, row_share) in row_shares.iter().enumerate() {
            let start = (first_row + offset) * from_stride;
            let line = &source.pixels[start..start + from_stride];
            for (sum, (first, column_shares)) in sums.iter_mut().zip(&columns) {
                let pixels = line[first * 4..].as_chunks::<4>().0.iter();
                for (pixel, column_share) in pixels.zip(column_shares) {
                    let alpha = f32::from(pixel[3]) * row_share * column_share;
                    sum[0] += f32::from(pixel[0]) * alpha;
                    sum[1] += f32::from(pixel[1]) * alpha;
                    sum[2] += f32::from(pixel[2]) * alpha;
                    sum[3] += alpha;
                }
            }
        }
        for (pixel, [red, green, blue, alpha]) in row.as_chunks_mut::<4>().0.iter_mut().zip(&sums) {
            if *alpha > 0.0 {
                pixel[0] = (red / alpha + 0.5).min(255.0) as u8;
                pixel[1] = (green / alpha + 0.5).min(255.0) as u8;
                pixel[2] = (blue / alpha + 0.5).min(255.0) as u8;
                pixel[3] = (alpha + 0.5).min(255.0) as u8;
            }
        }
    }
    Ok(target)
}
