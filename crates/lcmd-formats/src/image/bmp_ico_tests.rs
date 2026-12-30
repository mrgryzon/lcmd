//! BMP and ICO files made here (`tests/support/picture_builder.rs`) are decoded
//! and compared with the picture they were made of.

use super::tests::{EXACT, FULL, check, plain, run, with_alpha};
use super::*;

#[path = "../../tests/support/picture_builder.rs"]
mod builder;

use builder::{Bitmap, Original, Pixel, Png, RGB888, RGBA8888, bmp, ico, icon_bitmap, png};

/// Of an odd width, so that rows have padding and end within a byte.
const ODD: (u32, u32) = (13, 6);
/// What bit fields of 5 bits lose.
const FIVE_BITS: (f64, u8) = (3.0, 5);

/// The original in the colours that a picture of `bits` has.
fn in_palette(bits: u16, original: Original) -> impl Fn(u32, u32) -> Pixel {
    let palette = builder::palette(bits);
    move |x, y| palette[usize::from(builder::nearest(&palette, original(x, y)))]
}

fn check_bmp(
    kind: Bitmap,
    tolerance: (f64, u8),
    stored: Original,
    shown: impl Fn(u32, u32) -> Pixel,
) {
    for (width, height) in [FULL, ODD, (1, 1)] {
        let file = bmp(&kind, width, height, stored);
        check(
            (&format!("{kind:?}"), &file),
            (width, height),
            tolerance,
            &shown,
        );
    }
}

/// Every second column is transparent.
fn striped(x: u32, y: u32) -> Pixel {
    let [red, green, blue, _] = plain(x, y);
    [red, green, blue, if x.is_multiple_of(2) { 0 } else { 255 }]
}

/// The pixels, black where they are hidden.
fn without_hidden(picture: &RgbaPicture) -> Vec<Pixel> {
    let pixels = picture.pixels.as_chunks::<4>().0.iter();
    pixels
        .map(|pixel| if pixel[3] == 0 { [0; 4] } else { *pixel })
        .collect()
}

fn pixel(picture: &RgbaPicture, x: usize, y: usize) -> Pixel {
    let at = y * picture.stride() + x * 4;
    picture.pixels[at..at + 4].try_into().unwrap()
}

/// On every system, so that none needs a loader for them.
#[test]
fn bmp_and_ico_are_decoded_here() {
    for format in [PictureFormat::Bmp, PictureFormat::Ico] {
        assert!(format.is_decoded_here(), "{format:?}");
    }
}

#[test]
fn bmp_with_a_palette() {
    for bits in [1, 2, 4, 8] {
        for (header, top_down) in [
            (12, false),
            (40, false),
            (40, true),
            (64, false),
            (124, false),
        ] {
            let kind = Bitmap {
                header,
                top_down,
                ..Bitmap::new(bits)
            };
            check_bmp(kind, EXACT, &plain, in_palette(bits, &plain));
        }
    }
}

#[test]
fn bmp_with_run_lengths() {
    // Runs, and pixels one by one.
    let mixed = |x: u32, y: u32| plain(if y.is_multiple_of(2) { x } else { x / 9 * 9 }, y);
    for (bits, compression) in [(8, 1), (4, 2)] {
        for header in [40, 64, 108] {
            let kind = Bitmap {
                header,
                compression,
                ..Bitmap::new(bits)
            };
            check_bmp(kind, EXACT, &mixed, in_palette(bits, &mixed));
        }
    }
}

#[test]
fn bmp_with_true_colours() {
    for bits in [16, 24, 32] {
        let tolerance = if bits == 16 { FIVE_BITS } else { EXACT };
        for (header, top_down) in [(12, false), (40, false), (40, true), (108, false)] {
            // OS/2 has no 16 and 32 bits, but nothing forbids them.
            let kind = Bitmap {
                header,
                top_down,
                ..Bitmap::new(bits)
            };
            check_bmp(kind, tolerance, &plain, plain);
        }
    }
}

#[test]
fn bmp_with_bit_fields() {
    let kind = |header, bits, compression, masks| Bitmap {
        header,
        bits,
        compression,
        masks,
        top_down: false,
    };
    let bgr = [0x0000_00FF, 0x0000_FF00, 0x00FF_0000, 0];
    let ten_bits = [0x3FF0_0000, 0x000F_FC00, 0x0000_03FF, 0];
    for header in [40, 52, 56, 108, 124] {
        let short = kind(header, 16, 3, [0xF800, 0x07E0, 0x001F, 0]);
        check_bmp(short, FIVE_BITS, &plain, plain);
        for masks in [RGB888, bgr, ten_bits] {
            check_bmp(kind(header, 32, 3, masks), EXACT, &plain, plain);
        }
    }
    // With alpha.
    for kind in [
        kind(40, 32, 6, RGBA8888),
        kind(56, 32, 3, RGBA8888),
        kind(108, 32, 3, RGBA8888),
        kind(124, 32, 3, [0xFF, 0xFF00, 0x00FF_0000, 0xFF00_0000]),
        kind(124, 32, 0, RGBA8888),
    ] {
        check_bmp(kind, EXACT, &with_alpha, with_alpha);
    }
    let short = kind(124, 16, 3, [0x0F00, 0x00F0, 0x000F, 0xF000]);
    check_bmp(short, (6.0, 9), &with_alpha, with_alpha);
}

#[test]
fn an_empty_alpha_channel_is_opaque() {
    let clear = |x: u32, y: u32| {
        let [red, green, blue, _] = plain(x, y);
        [red, green, blue, 0]
    };
    let version_5 = Bitmap {
        header: 124,
        compression: 3,
        masks: RGBA8888,
        ..Bitmap::new(32)
    };
    check_bmp(version_5, EXACT, &clear, plain);
    // Without a word about alpha the fourth byte means nothing.
    let unused = Bitmap {
        masks: RGBA8888,
        ..Bitmap::new(32)
    };
    let mut file = bmp(&unused, FULL.0, FULL.1, &with_alpha);
    check(("unused", &file), FULL, EXACT, plain);
    // Nor do the fields of a header that has none.
    file[14 + 32] = 3;
    check(("unused, with a count", &file), FULL, EXACT, plain);
}

/// The first bytes of a bitmap with 2 colours, white and red, in RLE8.
fn rle8(width: u32, height: u32, data: &[u8]) -> Vec<u8> {
    let kind = Bitmap {
        compression: 1,
        ..Bitmap::new(8)
    };
    let mut file = bmp(&kind, width, height, &plain);
    let palette = 14 + 40;
    file.truncate(palette + 256 * 4);
    file[palette..palette + 8].copy_from_slice(&[255, 255, 255, 0, 0, 0, 255, 0]);
    file.extend(data);
    file
}

#[test]
fn run_lengths_that_skip_or_go_too_far() {
    let (white, red) = ([255; 4], [255, 0, 0, 255]);
    // One pixel; one to the right and one up; a run beyond the end of the row;
    // the end.
    let file = rle8(4, 3, &[1, 1, 0, 2, 1, 1, 200, 0, 9, 1, 0, 0, 0, 1]);
    let picture = run(&file, None).unwrap();
    assert_eq!(pixel(&picture, 0, 2), red);
    assert_eq!(pixel(&picture, 1, 1), [0; 4]);
    assert_eq!([2, 3].map(|x| pixel(&picture, x, 1)), [white; 2]);
    assert_eq!([0, 1, 2, 3].map(|x| pixel(&picture, x, 0)), [[0; 4]; 4]);
    // More rows than the picture has.
    let file = rle8(2, 1, &[2, 1, 0, 0, 2, 0, 0, 0, 2, 0]);
    let picture = run(&file, None).unwrap();
    assert_eq!([0, 1].map(|x| pixel(&picture, x, 0)), [red; 2]);
    // The mark at the end may be missing, pixels may not.
    assert!(run(&rle8(2, 2, &[2, 1, 0, 0, 2, 0]), None).is_ok());
    for data in [
        &[2, 1][..],
        &[2, 1, 0, 0, 1, 0],
        &[0, 200, 1, 1],
        &[0, 2, 1],
    ] {
        let result = run(&rle8(2, 2, data), None);
        assert_eq!(result, Err(PictureError::Damaged), "{data:?}");
    }
}

#[test]
fn a_bmp_with_odd_fields() {
    let file = bmp(&Bitmap::new(8), FULL.0, FULL.1, &plain);
    let shown = in_palette(8, &plain);
    // No offset of the pixels: they follow the palette.
    let mut changed = file.clone();
    changed[10..14].fill(0);
    check(("no offset", &changed), FULL, EXACT, &shown);
    // Only the padding of the last row is missing.
    let narrow = bmp(&Bitmap::new(24), 5, 2, &plain);
    check(("cut", &narrow[..narrow.len() - 1]), (5, 2), EXACT, plain);
    let damaged = |bytes: &[u8]| {
        assert_eq!(
            decode(bytes, PictureFormat::Bmp, None, &CancelToken::default()),
            Err(PictureError::Damaged)
        );
    };
    damaged(&narrow[..narrow.len() - 2]);
    damaged(b"BMW and other cars");
    damaged(b"BM");
    // Offset, header, width, height, bits, compression, colours.
    for (at, value) in [
        (10, u32::MAX),
        (14, 0),
        (14, 124 * 1024),
        (18, 0),
        (18, u32::MAX),
        (22, 0),
        (28, 7),
        (30, 2),
        (30, 3),
    ] {
        let mut changed = file.clone();
        changed[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
        if at == 14 && value > 124 {
            changed.resize(200 * 1024, 0);
            assert!(matches!(
                run(&changed, None),
                Err(PictureError::Unsupported(_))
            ));
        } else {
            damaged(&changed);
        }
    }
    // Fewer colours than indexes: the others are black.
    let mut changed = file.clone();
    changed[46..50].copy_from_slice(&1_u32.to_le_bytes());
    let picture = run(&changed, None).unwrap();
    assert_eq!(pixel(&picture, 63, 47), [0, 0, 0, 255]);
    // A JPEG or PNG inside is for a loader of the system.
    let mut changed = file;
    changed[30] = 4;
    assert!(matches!(
        run(&changed, None),
        Err(PictureError::Unsupported(_))
    ));
}

#[test]
fn an_icon_shows_its_mask() {
    for bits in [1, 4, 8, 16, 24, 32] {
        let file = ico(
            false,
            &[(16, 12, icon_bitmap(&Bitmap::new(bits), 16, 12, &striped))],
        );
        let picture = run(&file, None).unwrap();
        assert_eq!((picture.width, picture.height), (16, 12), "{bits}");
        for y in 0..12 {
            for x in 0..16 {
                let alpha = if x % 2 == 0 { 0 } else { 255 };
                assert_eq!(pixel(&picture, x, y)[3], alpha, "{bits}: {x}, {y}");
            }
        }
        // Without a mask nothing is hidden.
        let mut bitmap = icon_bitmap(&Bitmap::new(bits), 16, 12, &striped);
        bitmap.truncate(bitmap.len() - 12 * 4);
        let picture = run(&ico(false, &[(16, 12, bitmap)]), None).unwrap();
        assert!(
            picture
                .pixels
                .iter()
                .skip(3)
                .step_by(4)
                .all(|alpha| *alpha == 255)
        );
    }
}

#[test]
fn an_icon_with_alpha_needs_no_mask() {
    let kind = Bitmap {
        masks: RGBA8888,
        ..Bitmap::new(32)
    };
    let mut bitmap = icon_bitmap(&kind, FULL.0, FULL.1, &with_alpha);
    // A mask that would hide everything.
    let mask = bitmap.len() - 48 * 8;
    bitmap[mask..].fill(255);
    let file = ico(false, &[(FULL.0, FULL.1, bitmap)]);
    check(("alpha", &file), FULL, EXACT, with_alpha);
}

#[test]
fn the_largest_and_deepest_picture_of_an_icon_is_shown() {
    let filled = |bits: u16, side: u32, colour: Pixel| {
        let kind = Bitmap {
            masks: if bits == 32 {
                RGBA8888
            } else {
                Bitmap::new(bits).masks
            },
            ..Bitmap::new(bits)
        };
        (
            side,
            side,
            icon_bitmap(&kind, side, side, &move |_, _| colour),
        )
    };
    let rgba = Png {
        colour: 6,
        depth: 8,
        interlaced: false,
    };
    let (black, green) = ([0, 0, 0, 255], [0, 255, 0, 255]);
    let pictures = [
        filled(32, 16, black),
        filled(4, 48, black),
        filled(32, 48, green),
        filled(8, 48, black),
        filled(24, 32, black),
    ];
    for cursor in [false, true] {
        let file = ico(cursor, &pictures);
        assert_eq!(recognise(&file, OsStr::new("a")), Some(PictureFormat::Ico));
        let picture = run(&file, None).unwrap();
        assert_eq!((picture.width, pixel(&picture, 5, 5)), (48, green));
    }
    // A PNG file of 256 pixels, whose size is 0 in the directory, among them.
    let mut pictures = pictures.to_vec();
    pictures[2] = filled(32, 48, black);
    pictures.insert(
        1,
        (256, 256, png(rgba, 256, 256, false, &move |_, _| green)),
    );
    let picture = run(&ico(false, &pictures), None).unwrap();
    assert_eq!((picture.width, pixel(&picture, 200, 200)), (256, green));
    let small = run(&ico(false, &pictures), Some(64)).unwrap();
    assert_eq!((small.width, small.height), (64, 64));
    // One whose header cannot be read is passed over.
    pictures[1].2[0] = 0;
    let picture = run(&ico(false, &pictures), None).unwrap();
    assert_eq!(picture.width, 48);
}

#[test]
fn an_icon_without_a_picture_is_damaged() {
    let file = ico(
        false,
        &[(16, 16, icon_bitmap(&Bitmap::new(24), 16, 16, &plain))],
    );
    let result = |bytes: &[u8]| decode(bytes, PictureFormat::Ico, None, &CancelToken::default());
    assert!(result(&file).is_ok());
    for cut in [0, 4, 6, 21, 40, 62, 500] {
        assert_eq!(result(&file[..cut]), Err(PictureError::Damaged), "{cut}");
    }
    // Compressed, and of no rows.
    for (at, value) in [(22 + 16, 1), (22 + 8, 1)] {
        let mut changed = file.clone();
        changed[at] = value;
        assert_eq!(result(&changed), Err(PictureError::Damaged), "{at}");
    }
    let mut wide = file;
    wide[22 + 4..22 + 8].copy_from_slice(&9000_u32.to_le_bytes());
    assert_eq!(
        result(&wide),
        Err(PictureError::TooLarge {
            width: 9000,
            height: 16
        })
    );
}

fn in_icon(png: Vec<u8>, (width, height): (u32, u32)) -> Vec<u8> {
    ico(false, &[(width, height, png)])
}

#[test]
fn every_kind_of_png_in_an_icon() {
    let grey = |x: u32, y: u32| {
        let [red, _, _, alpha] = with_alpha(x, y);
        [red, red, red, alpha]
    };
    for interlaced in [false, true] {
        for size in [FULL, ODD, (1, 1), (3, 5)] {
            for (colour, depth) in [
                (0, 1),
                (0, 2),
                (0, 4),
                (0, 8),
                (0, 16),
                (2, 8),
                (2, 16),
                (3, 1),
                (3, 2),
                (3, 4),
                (3, 8),
                (4, 8),
                (4, 16),
                (6, 8),
                (6, 16),
            ] {
                let kind = Png {
                    colour,
                    depth,
                    interlaced,
                };
                let file = in_icon(png(kind, size.0, size.1, false, &with_alpha), size);
                let palette = in_palette(u16::from(depth.min(8)), &plain);
                let opaque = |[red, green, blue, _]: Pixel| [red, green, blue, 255];
                check((&format!("{kind:?}"), &file), size, EXACT, |x, y| {
                    match colour {
                        // The high bits, spread over all 8.
                        0 if depth < 8 => {
                            let most = (1_u16 << depth) - 1;
                            let value = u16::from(grey(x, y)[0] >> (8 - depth)) * 255 / most;
                            let value = u8::try_from(value).unwrap();
                            [value, value, value, 255]
                        }
                        0 => opaque(grey(x, y)),
                        2 => plain(x, y),
                        3 => palette(x, y),
                        4 => grey(x, y),
                        _ => with_alpha(x, y),
                    }
                });
            }
        }
    }
}

#[test]
fn a_png_with_a_transparent_colour() {
    let halves = |x: u32, _: u32| {
        if x < 8 {
            [255, 0, 0, 255]
        } else {
            [0, 255, 255, 255]
        }
    };
    for (colour, depth) in [(0, 1), (0, 8), (0, 16), (2, 8), (2, 16), (3, 4), (3, 8)] {
        let kind = Png {
            colour,
            depth,
            interlaced: false,
        };
        let picture = run(&in_icon(png(kind, 16, 4, true, &halves), (16, 4)), None).unwrap();
        // For 4 bits the palette is grey: both halves have a colour of their own.
        let alphas = [pixel(&picture, 0, 0)[3], pixel(&picture, 15, 3)[3]];
        assert_eq!(alphas, [0, 255], "{kind:?}");
    }
}

#[test]
fn a_damaged_png_in_an_icon() {
    let kind = Png {
        colour: 6,
        depth: 8,
        interlaced: false,
    };
    let sound = png(kind, 64, 48, false, &with_alpha);
    let result = |png: Vec<u8>| run(&in_icon(png, FULL), None);
    assert!(result(sound.clone()).is_ok());
    let data = sound.windows(4).position(|four| four == b"IDAT").unwrap();
    // A wrong checksum, and the data cut short.
    let mut changed = sound.clone();
    changed[data + 20] ^= 1;
    assert_eq!(result(changed), Err(PictureError::Damaged));
    let mut cut = sound[..data - 4].to_vec();
    assert_eq!(result(cut.clone()), Err(PictureError::Damaged));
    cut.extend(builder::png_chunk(*b"IDAT", &sound[data + 4..data + 50]));
    cut.extend(builder::png_chunk(*b"IEND", b""));
    assert_eq!(result(cut), Err(PictureError::Damaged));
    // A palette that is not there.
    let indexed = Png { colour: 3, ..kind };
    let mut indexed = png(indexed, 64, 48, false, &plain);
    let at = indexed.windows(4).position(|four| four == b"PLTE").unwrap();
    indexed.drain(at - 4..at + 8 + 256 * 3);
    assert_eq!(result(indexed), Err(PictureError::Damaged));
}

#[test]
fn bmp_and_ico_past_their_time_stop() {
    let control = Control {
        cancel: CancelToken::default(),
        deadline: Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
    };
    let bitmap = bmp(&Bitmap::new(24), 64, 48, &plain);
    let icon = ico(
        false,
        &[(16, 16, icon_bitmap(&Bitmap::new(24), 16, 16, &plain))],
    );
    for result in [
        super::bmp::decode(&bitmap, &control),
        super::ico::decode(&icon, &control),
    ] {
        assert_eq!(result.err(), Some(PictureError::TimedOut));
    }
}

/// Every entry of a full directory names the same PNG file, whose first chunk
/// is as long as the rest of the file: it must not be read for each of them.
#[test]
fn many_entries_with_one_long_chunk_take_no_time() {
    const ENTRIES: usize = 65_535;
    const CHUNK: usize = 16 << 20;
    let good = icon_bitmap(&Bitmap::new(24), 16, 16, &plain);
    let good_at = 6 + 16 * ENTRIES;
    let png_at = good_at + good.len();
    let mut long = super::png::SIGNATURE.to_vec();
    long.extend(u32::try_from(CHUNK).unwrap().to_be_bytes());
    long.extend(b"IHDR");
    long.resize(long.len() + CHUNK + 4, 0);
    let entry = |length: usize, at: usize| {
        let mut entry = vec![0; 8];
        for value in [length, at] {
            entry.extend(u32::try_from(value).unwrap().to_le_bytes());
        }
        entry
    };
    let mut file = vec![0, 0, 1, 0, 255, 255];
    file.extend(entry(long.len(), png_at).repeat(ENTRIES));
    file.extend(&good);
    file.extend(&long);
    let control = Control {
        cancel: CancelToken::default(),
        deadline: Instant::now() + TIME_LIMIT,
    };
    let started = Instant::now();
    let result = super::ico::decode(&file, &control);
    assert_eq!(result.err(), Some(PictureError::Damaged));
    // The one good picture, at the end of the directory.
    let mut with_good = file.clone();
    with_good[good_at - 16..good_at].copy_from_slice(&entry(good.len(), good_at));
    let found = super::ico::decode(&with_good, &control).unwrap();
    assert_eq!((found.picture.width, found.picture.height), (16, 16));
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    // Without a picture only the walk over the directory can notice this.
    control.cancel.cancel();
    let result = super::ico::decode(&file, &control);
    assert_eq!(result.err(), Some(PictureError::Cancelled));
}

/// The colours next to hidden pixels stay clean when an icon is scaled down.
#[test]
fn hidden_pixels_do_not_colour_a_thumbnail() {
    let red_and_hidden = |x: u32, _: u32| {
        if x < 8 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 0]
        }
    };
    let bitmap = icon_bitmap(&Bitmap::new(24), 16, 16, &red_and_hidden);
    let small = run(&ico(false, &[(16, 16, bitmap)]), Some(3)).unwrap();
    let shown = without_hidden(&small);
    assert!(shown.iter().any(|pixel| pixel[3] > 0 && pixel[3] < 255));
    assert!(shown.iter().all(|pixel| pixel[2] == 0), "{shown:?}");
}
