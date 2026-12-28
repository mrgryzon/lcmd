//! Scaling a picture placed as `cover` once to the size it is drawn at.

/// Which source pixels make one new pixel along one side, and how much each.
struct Taps {
    first: usize,
    weights: Vec<f32>,
}

/// The taps of the `count` new pixels of one side: the part of `source`
/// pixels that starts at `start`, each new pixel `step` source pixels wide.
/// Shrinking averages all a new pixel covers (no aliasing), enlarging takes
/// the two nearest (smooth).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn taps(source: usize, start: f64, step: f64, count: usize) -> Vec<Taps> {
    let last = source - 1;
    (0..count)
        .map(|at| {
            if step > 1.0 {
                let from = (start + at as f64 * step).max(0.0);
                let to = (start + (at + 1) as f64 * step).min(source as f64);
                let first = (from as usize).min(last);
                let end = (to.ceil() as usize).clamp(first + 1, source);
                let mut weights: Vec<f32> = (first..end)
                    .map(|pixel| (to.min((pixel + 1) as f64) - from.max(pixel as f64)).max(0.0))
                    .map(|covered| covered as f32)
                    .collect();
                let sum: f32 = weights.iter().sum();
                if sum > 0.0 {
                    for weight in &mut weights {
                        *weight /= sum;
                    }
                } else {
                    weights[0] = 1.0;
                }
                Taps { first, weights }
            } else {
                let middle = (start + (at as f64 + 0.5) * step - 0.5).clamp(0.0, last as f64);
                let first = (middle as usize).min(last);
                let next = (middle - first as f64) as f32;
                let weights = if first < last && next > 0.0 {
                    vec![1.0 - next, next]
                } else {
                    vec![1.0]
                };
                Taps { first, weights }
            }
        })
        .collect()
}

/// What a `width` x `height` area shows of the picture `rgba` (straight
/// alpha, rows `stride` bytes apart) placed as `cover`: scaled to fill it,
/// centred, the rest cut off.
///
/// The result has the area's size, rows of `width * 4` bytes, in the order
/// blue, green, red, alpha with the colours multiplied by the alpha, which is
/// itself multiplied by `opacity`. It is empty when a side is 0 or `rgba` is
/// too short for its size.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
pub fn scale_to_cover(
    rgba: &[u8],
    (source_width, source_height, stride): (usize, usize, usize),
    (width, height): (usize, usize),
    opacity: f64,
) -> Vec<u8> {
    let whole = source_width > 0
        && source_height > 0
        && stride >= source_width * 4
        && rgba.len() >= stride * (source_height - 1) + source_width * 4;
    if !whole || width == 0 || height == 0 {
        return Vec::new();
    }
    // Only the veil to apply: no need to weigh pixels.
    if (width, height) == (source_width, source_height) {
        return faded(rgba, (source_width, source_height, stride), opacity);
    }
    let scale = (width as f64 / source_width as f64).max(height as f64 / source_height as f64);
    let step = scale.recip();
    let columns = taps(
        source_width,
        (source_width as f64 - width as f64 * step) / 2.0,
        step,
        width,
    );
    let rows = taps(
        source_height,
        (source_height as f64 - height as f64 * step) / 2.0,
        step,
        height,
    );
    let opacity = opacity.clamp(0.0, 1.0) as f32;
    // One source row made as narrow (or wide) as the area.
    let across = |row: usize, out: &mut Vec<[f32; 4]>| {
        let row = &rgba[row * stride..row * stride + source_width * 4];
        out.clear();
        out.extend(columns.iter().map(|taps| {
            let mut sum = [0.0_f32; 4];
            for (pixel, &weight) in row[taps.first * 4..]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(&taps.weights)
            {
                let alpha = f32::from(pixel[3]) * opacity * weight;
                let colour = alpha / 255.0;
                sum[0] += f32::from(pixel[2]) * colour;
                sum[1] += f32::from(pixel[1]) * colour;
                sum[2] += f32::from(pixel[0]) * colour;
                sum[3] += alpha;
            }
            sum
        }));
    };
    let mut out = Vec::with_capacity(width * height * 4);
    // The last two rows made: rows of the area share their source rows.
    let mut made: [(usize, Vec<[f32; 4]>); 2] =
        [(usize::MAX, Vec::new()), (usize::MAX, Vec::new())];
    let mut sum = vec![[0.0_f32; 4]; width];
    for taps in &rows {
        sum.fill([0.0; 4]);
        for (row, &weight) in (taps.first..).zip(&taps.weights) {
            let slot = row % 2;
            if made[slot].0 != row {
                across(row, &mut made[slot].1);
                made[slot].0 = row;
            }
            for (total, pixel) in sum.iter_mut().zip(&made[slot].1) {
                for (total, value) in total.iter_mut().zip(pixel) {
                    *total += value * weight;
                }
            }
        }
        out.extend(
            sum.iter()
                .flatten()
                .map(|value| value.round().clamp(0.0, 255.0) as u8),
        );
    }
    out
}

/// The whole picture in the form of [`scale_to_cover`].
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn faded(rgba: &[u8], (width, height, stride): (usize, usize, usize), opacity: f64) -> Vec<u8> {
    let opacity = opacity.clamp(0.0, 1.0) as f32;
    let mut out = Vec::with_capacity(width * height * 4);
    for row in rgba.chunks(stride).take(height) {
        for pixel in row[..width * 4].as_chunks::<4>().0 {
            let alpha = f32::from(pixel[3]) * opacity;
            let part = alpha / 255.0;
            let [red, green, blue] =
                [0, 1, 2].map(|at| (f32::from(pixel[at]) * part).round() as u8);
            out.extend_from_slice(&[blue, green, red, alpha.round() as u8]);
        }
    }
    out
}

#[cfg(test)]
#[path = "cover_tests.rs"]
mod tests;
