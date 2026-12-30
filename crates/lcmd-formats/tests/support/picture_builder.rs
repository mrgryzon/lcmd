//! Builds BMP, ICO, CUR and PNG files of any size from a function that gives
//! the colour (red, green, blue, alpha) of each pixel.

use std::io::Write;

pub type Pixel = [u8; 4];
pub type Original<'a> = &'a dyn Fn(u32, u32) -> Pixel;

/// How a bitmap is stored.
#[derive(Clone, Copy, Debug)]
pub struct Bitmap {
    /// The length of the header: 12 (OS/2 1.x), 40, 52, 56, 64 (OS/2 2.x), 108
    /// or 124.
    pub header: u32,
    pub bits: u16,
    /// 0: none, 1: RLE8, 2: RLE4, 3: bit fields, 6: bit fields with alpha.
    pub compression: u32,
    /// The bit fields of red, green, blue and alpha.
    pub masks: [u32; 4],
    pub top_down: bool,
}

pub const RGB888: [u32; 4] = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0];
pub const RGBA8888: [u32; 4] = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];

impl Bitmap {
    pub const fn new(bits: u16) -> Self {
        let masks = if bits == 16 {
            [0x7C00, 0x03E0, 0x001F, 0]
        } else {
            RGB888
        };
        Self {
            header: 40,
            bits,
            compression: 0,
            masks,
            top_down: false,
        }
    }
}

/// The colours of pictures with up to 8 bits per pixel: greys, or for 8 bits 8
/// steps of red and of green and 4 of blue.
pub fn palette(bits: u16) -> Vec<Pixel> {
    let step = |value: usize, steps: usize| u8::try_from(value * 255 / (steps - 1)).unwrap();
    let count = 1 << bits;
    (0..count)
        .map(|index| {
            if bits == 8 {
                let (red, green, blue) = (index >> 5, index >> 2 & 7, index & 3);
                [step(red, 8), step(green, 8), step(blue, 4), 255]
            } else {
                let grey = step(index, count);
                [grey, grey, grey, 255]
            }
        })
        .collect()
}

/// The number of the palette's colour that is closest to `pixel`.
pub fn nearest(palette: &[Pixel], pixel: Pixel) -> u8 {
    let distance = |colour: &Pixel| -> u32 {
        let channels = colour[..3].iter().zip(&pixel[..3]);
        channels
            .map(|(one, other)| u32::from(one.abs_diff(*other)).pow(2))
            .sum()
    };
    let best = (0..palette.len()).min_by_key(|index| distance(&palette[*index]));
    u8::try_from(best.unwrap()).unwrap()
}

/// Packs values of `bits` bits, the first into the highest bits.
fn packed(values: &[u8], bits: u16) -> Vec<u8> {
    let per_byte = usize::from(8 / bits);
    values
        .chunks(per_byte)
        .map(|chunk| {
            (0..per_byte).fold(0, |byte, index| {
                let value = chunk.get(index).copied().unwrap_or(0);
                if bits == 8 {
                    value
                } else {
                    byte << bits | value
                }
            })
        })
        .collect()
}

/// One row as RLE: runs, stretches of three pixels and more as they are, and the
/// mark of its end.
fn run_lengths(values: &[u8], bits: u16) -> Vec<u8> {
    let mut row = Vec::new();
    let mut rest = values;
    while let Some(first) = rest.first() {
        let run = rest.iter().take(255).take_while(|value| *value == first);
        let run = run.count();
        let stretch = rest.len().min(7);
        if run < 3 && stretch >= 3 {
            row.extend([0, u8::try_from(stretch).unwrap()]);
            let mut stored = packed(&rest[..stretch], bits);
            stored.resize(stored.len().next_multiple_of(2), 0);
            row.extend(stored);
            rest = &rest[stretch..];
        } else {
            let value = if bits == 4 {
                first << 4 | first
            } else {
                *first
            };
            row.extend([u8::try_from(run).unwrap(), value]);
            rest = &rest[run..];
        }
    }
    row.extend([0, 0]);
    row
}

fn fields(masks: [u32; 4], pixel: Pixel) -> u32 {
    let channels = masks.iter().zip(pixel);
    channels.fold(0, |value, (mask, channel)| {
        if *mask == 0 {
            return value;
        }
        let most = u64::from(mask >> mask.trailing_zeros());
        let scaled = (u64::from(channel) * most + 127) / 255;
        value | u32::try_from(scaled).unwrap() << mask.trailing_zeros()
    })
}

/// The bitmap: its header and colours, then its pixels.
fn dib(kind: &Bitmap, width: u32, height: u32, rows: u32, original: Original) -> [Vec<u8>; 2] {
    let mut head = kind.header.to_le_bytes().to_vec();
    if kind.header == 12 {
        for value in [width, height, 1, kind.bits.into()] {
            head.extend(u16::try_from(value).unwrap().to_le_bytes());
        }
    } else {
        head.extend(width.to_le_bytes());
        let signed = i32::try_from(rows).unwrap();
        head.extend(if kind.top_down { -signed } else { signed }.to_le_bytes());
        head.extend([1, 0]);
        head.extend(kind.bits.to_le_bytes());
        head.extend(kind.compression.to_le_bytes());
        head.resize(40, 0);
        if kind.header != 64 && (kind.header > 40 || kind.compression >= 3) {
            let count = match (kind.header, kind.compression) {
                (52, _) | (40, 3) => 3,
                _ => 4,
            };
            head.extend(
                kind.masks[..count]
                    .iter()
                    .flat_map(|mask| mask.to_le_bytes()),
            );
        }
        head.resize(head.len().max(kind.header as usize), 0);
    }
    let colours = if kind.bits <= 8 {
        palette(kind.bits)
    } else {
        Vec::new()
    };
    for [red, green, blue, _] in &colours {
        head.extend([blue, green, red]);
        if kind.header != 12 {
            head.push(0);
        }
    }
    let mut data = Vec::new();
    for row in 0..height {
        let y = if kind.top_down { row } else { height - 1 - row };
        let pixels = (0..width).map(|x| original(x, y));
        let start = data.len();
        match kind.bits {
            24 => data.extend(pixels.flat_map(|[red, green, blue, _]| [blue, green, red])),
            bits @ (16 | 32) => {
                for pixel in pixels {
                    let value = fields(kind.masks, pixel).to_le_bytes();
                    data.extend(&value[..usize::from(bits / 8)]);
                }
            }
            bits => {
                let values: Vec<u8> = pixels.map(|pixel| nearest(&colours, pixel)).collect();
                if matches!(kind.compression, 1 | 2) {
                    data.extend(run_lengths(&values, bits));
                    continue;
                }
                data.extend(packed(&values, bits));
            }
        }
        data.resize(start + (data.len() - start).next_multiple_of(4), 0);
    }
    if matches!(kind.compression, 1 | 2) {
        data.extend([0, 1]);
    }
    [head, data]
}

pub fn bmp(kind: &Bitmap, width: u32, height: u32, original: Original) -> Vec<u8> {
    let [head, data] = dib(kind, width, height, height, original);
    let at = 14 + head.len();
    let mut file = b"BM".to_vec();
    for value in [at + data.len(), 0, at] {
        file.extend(u32::try_from(value).unwrap().to_le_bytes());
    }
    file.extend(head);
    file.extend(data);
    file
}

/// A bitmap for an icon file, with a mask that hides the pixels with an alpha
/// of 0.
pub fn icon_bitmap(kind: &Bitmap, width: u32, height: u32, original: Original) -> Vec<u8> {
    let [mut file, data] = dib(kind, width, height, height * 2, original);
    file.extend(data);
    for row in 0..height {
        let y = if kind.top_down { row } else { height - 1 - row };
        let hidden: Vec<u8> = (0..width)
            .map(|x| u8::from(original(x, y)[3] == 0))
            .collect();
        let mut mask = packed(&hidden, 1);
        mask.resize(mask.len().next_multiple_of(4), 0);
        file.extend(mask);
    }
    file
}

/// An icon file (`cursor`: a cursor file) of these pictures, given with their
/// width and height.
pub fn ico(cursor: bool, pictures: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
    let count = u16::try_from(pictures.len()).unwrap();
    let mut file = vec![0, 0, if cursor { 2 } else { 1 }, 0];
    file.extend(count.to_le_bytes());
    let mut at = 6 + 16 * pictures.len();
    for (width, height, data) in pictures {
        // 256 is written as 0.
        file.extend([width, height].map(|side| u8::try_from(side % 256).unwrap()));
        // Of a cursor the hot spot, else planes and bits, which nothing needs.
        file.extend([0, 0, 5, 0, 7, 0]);
        for value in [data.len(), at] {
            file.extend(u32::try_from(value).unwrap().to_le_bytes());
        }
        at += data.len();
    }
    file.extend(pictures.iter().flat_map(|(_, _, data)| data));
    file
}

/// How a PNG file is stored.
#[derive(Clone, Copy, Debug)]
pub struct Png {
    /// 0: grey, 2: RGB, 3: palette, 4: grey with alpha, 6: RGB with alpha.
    pub colour: u8,
    pub depth: u8,
    pub interlaced: bool,
}

pub fn png_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let checked = [&kind[..], data].concat();
    let length = u32::try_from(data.len()).unwrap().to_be_bytes();
    let checksum = crc32fast::hash(&checked).to_be_bytes();
    [&length[..], &checked, &checksum].concat()
}

/// A PNG file with a filter of its own for each row, in turn, and its data in
/// chunks of 100 bytes. The first pixel's colour is transparent where the
/// format has one transparent colour (`hide`).
pub fn png(kind: Png, width: u32, height: u32, hide: bool, original: Original) -> Vec<u8> {
    let colours = palette(u16::from(kind.depth.min(8)));
    let stored = |x: u32, y: u32| -> Vec<u8> {
        let pixel = original(x, y);
        let [red, green, blue, alpha] = pixel;
        match kind.colour {
            0 => vec![red],
            2 => vec![red, green, blue],
            3 => vec![nearest(&colours, pixel)],
            4 => vec![red, alpha],
            _ => vec![red, green, blue, alpha],
        }
    };
    // Channels of less than 8 bits keep the high ones; those of 16 are doubled.
    let row_of = |xs: &[u32], y: u32| -> Vec<u8> {
        let values: Vec<u8> = xs.iter().flat_map(|x| stored(*x, y)).collect();
        match kind.depth {
            16 => values.iter().flat_map(|value| [*value; 2]).collect(),
            8 => values,
            depth if kind.colour == 3 => packed(&values, depth.into()),
            depth => {
                let values: Vec<u8> = values.iter().map(|value| value >> (8 - depth)).collect();
                packed(&values, depth.into())
            }
        }
    };
    let passes: &[[u32; 4]] = if kind.interlaced {
        &[
            [0, 0, 8, 8],
            [4, 0, 8, 8],
            [0, 4, 4, 8],
            [2, 0, 4, 4],
            [0, 2, 2, 4],
            [1, 0, 2, 2],
            [0, 1, 1, 2],
        ]
    } else {
        &[[0, 0, 1, 1]]
    };
    let step = (stored(0, 0).len() * usize::from(kind.depth) / 8).max(1);
    let mut data = Vec::new();
    for [left, top, right, down] in passes {
        let xs: Vec<u32> = (*left..width).step_by(*right as usize).collect();
        if xs.is_empty() {
            continue;
        }
        let mut before = vec![0; row_of(&xs, 0).len()];
        for (filter, y) in (0..5).cycle().zip((*top..height).step_by(*down as usize)) {
            let row = row_of(&xs, y);
            data.push(filter);
            data.extend((0..row.len()).map(|at| {
                let back = |row: &[u8]| at.checked_sub(step).map_or(0, |at| i32::from(row[at]));
                let (left, above, corner) = (back(&row), i32::from(before[at]), back(&before));
                let guess = match filter {
                    0 => 0,
                    1 => left,
                    2 => above,
                    3 => i32::midpoint(left, above),
                    _ => {
                        let near = left + above - corner;
                        let choices = [left, above, corner];
                        choices
                            .into_iter()
                            .min_by_key(|one| (near - one).abs())
                            .unwrap()
                    }
                };
                row[at].wrapping_sub(u8::try_from(guess).unwrap())
            }));
            before = row;
        }
    }
    let mut packer = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    packer.write_all(&data).unwrap();
    let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
    header.extend([kind.depth, kind.colour, 0, 0, kind.interlaced.into()]);
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    file.extend(png_chunk(*b"IHDR", &header));
    file.extend(png_chunk(*b"tEXt", b"Comment\0skipped"));
    if kind.colour == 3 {
        let colours: Vec<u8> = colours
            .iter()
            .flat_map(|colour| colour[..3].to_vec())
            .collect();
        file.extend(png_chunk(*b"PLTE", &colours));
    }
    if hide && matches!(kind.colour, 0 | 2) {
        let hidden = stored(0, 0).into_iter().flat_map(|value| match kind.depth {
            16 => [value, value],
            depth => [0, value >> (8 - depth)],
        });
        file.extend(png_chunk(*b"tRNS", &hidden.collect::<Vec<u8>>()));
    } else if hide && kind.colour == 3 {
        let mut alpha = vec![255; usize::from(stored(0, 0)[0])];
        alpha.push(0);
        file.extend(png_chunk(*b"tRNS", &alpha));
    }
    for part in packer.finish().unwrap().chunks(100) {
        file.extend(png_chunk(*b"IDAT", part));
    }
    file.extend(png_chunk(*b"IEND", b""));
    file
}
