//! A BMP and an ICO file of 64 by 48 pixels, made here: red grows to the right
//! and green downwards, as in the picture fixtures of `lcmd-formats`.

use gtk::gdk_pixbuf::{Colorspace, Pixbuf};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

/// Red, green and blue of each pixel of a row.
fn row(y: u32, width: u32, height: u32) -> impl Iterator<Item = [u8; 3]> {
    let part = |at: u32, side: u32| u8::try_from(at * 255 / (side - 1)).unwrap();
    (0..width).map(move |x| [part(x, width), part(y, height), 128])
}

/// The header of a bitmap with 24 bits per pixel, of `rows` rows.
fn header(width: u32, rows: u32) -> Vec<u8> {
    let mut header: Vec<u8> = [40, width, rows, 1 | 24 << 16]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    header.resize(40, 0);
    header
}

/// The rows from the bottom; the width has to be a multiple of 4.
fn pixels(width: u32, height: u32) -> Vec<u8> {
    let rows = (0..height).rev().flat_map(|y| row(y, width, height));
    rows.flat_map(|[red, green, blue]| [blue, green, red])
        .collect()
}

pub fn bmp() -> Vec<u8> {
    let data = [header(WIDTH, HEIGHT), pixels(WIDTH, HEIGHT)].concat();
    let length = u32::try_from(14 + data.len()).unwrap();
    let mut file = b"BM".to_vec();
    file.extend([length, 0, 54].iter().flat_map(|value| value.to_le_bytes()));
    file.extend(data);
    file
}

/// A small bitmap and a PNG file with the larger picture.
pub fn ico() -> Vec<u8> {
    let mask = vec![0; 4 * 12];
    let small = [header(16, 24), pixels(16, 12), mask].concat();
    let rows = (0..HEIGHT).flat_map(|y| row(y, WIDTH, HEIGHT)).flatten();
    let pixbuf = Pixbuf::from_bytes(
        &glib::Bytes::from_owned(rows.collect::<Vec<u8>>()),
        Colorspace::Rgb,
        false,
        8,
        64,
        48,
        64 * 3,
    );
    let large = pixbuf.save_to_bufferv("png", &[]).unwrap();
    let mut file = vec![0, 0, 1, 0, 2, 0];
    let mut at = 6 + 2 * 16;
    for (width, height, data) in [(16, 12, &small), (64, 48, &large)] {
        file.extend([width, height, 0, 0, 1, 0, 24, 0]);
        let length = u32::try_from(data.len()).unwrap();
        file.extend([length, at].iter().flat_map(|value| value.to_le_bytes()));
        at += length;
    }
    file.extend(small);
    file.extend(large);
    file
}
