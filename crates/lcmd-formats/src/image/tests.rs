//! Every fixture (`tests/fixtures/image/`, see its README) is decoded by lcmd's
//! own decoders and compared with the original, whose pixels are computed here
//! as `make.sh` does.

use std::ffi::OsStr;

use super::*;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

macro_rules! fixture {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!("../../tests/fixtures/image/", $name)).as_slice(),
        )
    };
}

pub(super) type Fixture<'a> = (&'a str, &'a [u8]);
type Pixel = [u8; 4];

fn channel(at: u32, side: u32) -> u8 {
    u8::try_from(at * 255 / (side - 1)).unwrap()
}

/// The original at a size: red grows to the right, green downwards.
fn colours(x: u32, y: u32, width: u32, height: u32) -> Pixel {
    [channel(x, width), channel(y, height), 128, 255]
}

pub(super) fn with_alpha(x: u32, y: u32) -> Pixel {
    let [red, green, blue, _] = colours(x, y, WIDTH, HEIGHT);
    let alpha = u8::try_from(255 - x * 128 / (WIDTH - 1)).unwrap();
    [red, green, blue, alpha]
}

fn grey(x: u32, _: u32) -> Pixel {
    let grey = channel(x, WIDTH);
    [grey, grey, grey, 255]
}

pub(super) fn plain(x: u32, y: u32) -> Pixel {
    colours(x, y, WIDTH, HEIGHT)
}

pub(super) fn run(bytes: &[u8], max_edge: Option<u32>) -> Result<RgbaPicture, PictureError> {
    let format = recognise(bytes, OsStr::new("")).expect("a picture");
    decode(bytes, format, max_edge, &CancelToken::default())
}

/// The mean and the largest difference of a channel from the original.
fn difference(picture: &RgbaPicture, original: impl Fn(u32, u32) -> Pixel) -> (f64, u8) {
    let (mut sum, mut most) = (0_u64, 0);
    for (y, row) in (0..).zip(picture.pixels.chunks_exact(picture.stride())) {
        for (x, pixel) in (0..).zip(row.as_chunks::<4>().0.iter()) {
            for (found, wanted) in pixel.iter().zip(original(x, y)) {
                let off = found.abs_diff(wanted);
                sum += u64::from(off);
                most = most.max(off);
            }
        }
    }
    (sum as f64 / picture.pixels.len() as f64, most)
}

#[track_caller]
pub(super) fn check(
    (name, bytes): Fixture<'_>,
    size: (u32, u32),
    tolerance: (f64, u8),
    original: impl Fn(u32, u32) -> Pixel,
) {
    let picture = run(bytes, None).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!((picture.width, picture.height), size, "{name}");
    assert_eq!(picture.pixels.len(), size.0 as usize * size.1 as usize * 4);
    let (mean, most) = difference(&picture, original);
    assert!(
        mean <= tolerance.0 && most <= tolerance.1,
        "{name}: mean {mean:.2}, most {most}"
    );
}

pub(super) const FULL: (u32, u32) = (WIDTH, HEIGHT);
const TURNED: (u32, u32) = (HEIGHT, WIDTH);
pub(super) const EXACT: (f64, u8) = (0.0, 0);
const CLOSE: (f64, u8) = (3.0, 24);

#[test]
fn webp() {
    check(fixture!("lossless.webp"), FULL, EXACT, plain);
    check(fixture!("lossy.webp"), FULL, CLOSE, plain);
    check(fixture!("lossless-alpha.webp"), FULL, EXACT, with_alpha);
    check(fixture!("lossy-alpha.webp"), FULL, CLOSE, with_alpha);
    // The first frame of an animation.
    check(fixture!("animated.webp"), FULL, EXACT, plain);
}

#[test]
fn jpeg_xl() {
    check(fixture!("lossless.jxl"), FULL, EXACT, plain);
    check(fixture!("lossy.jxl"), FULL, CLOSE, plain);
    check(fixture!("from-jpeg.jxl"), FULL, CLOSE, plain);
    check(fixture!("alpha.jxl"), FULL, EXACT, with_alpha);
    check(fixture!("gray.jxl"), FULL, EXACT, grey);
    // A quarter turn to the right.
    check(fixture!("rotated.jxl"), TURNED, CLOSE, |x, y| {
        plain(y, HEIGHT - 1 - x)
    });
}

#[cfg(avif_decoder)]
#[test]
fn avif() {
    for fixture in [
        fixture!("8bit-420.avif"),
        fixture!("8bit-422-limited.avif"),
        fixture!("8bit-444.avif"),
        fixture!("10bit-420.avif"),
        fixture!("12bit-444.avif"),
        fixture!("progressive.avif"),
    ] {
        check(fixture, FULL, CLOSE, plain);
    }
    check(fixture!("lossless.avif"), FULL, EXACT, plain);
    check(fixture!("gray.avif"), FULL, CLOSE, grey);
    check(fixture!("alpha.avif"), FULL, CLOSE, with_alpha);
    check(
        fixture!("alpha-premultiplied.avif"),
        FULL,
        CLOSE,
        with_alpha,
    );
    check(fixture!("grid.avif"), (128, 64), CLOSE, |x, y| {
        colours(x, y, 128, 64)
    });
}

#[cfg(avif_decoder)]
#[test]
fn avif_is_turned_and_mirrored_as_the_file_says() {
    // `irot` 1: a quarter turn to the left.
    check(fixture!("rotated.avif"), TURNED, CLOSE, |x, y| {
        plain(WIDTH - 1 - y, x)
    });
    // `imir` 1: left and right change places.
    check(fixture!("mirrored.avif"), FULL, CLOSE, |x, y| {
        plain(WIDTH - 1 - x, y)
    });
}

/// The brightness at the left and the right end of the bottom row.
fn ends(bytes: &[u8]) -> (Pixel, Pixel) {
    let picture = run(bytes, None).unwrap();
    let row = picture
        .pixels
        .chunks_exact(picture.stride())
        .last()
        .unwrap();
    let mut pixels = row.as_chunks::<4>().0.iter().copied();
    (pixels.next().unwrap(), pixels.next_back().unwrap())
}

#[test]
fn hdr_is_reduced_to_srgb() {
    let mut fixtures = vec![fixture!("hdr-pq.jxl")];
    if cfg!(avif_decoder) {
        fixtures.push(fixture!("hdr-pq.avif"));
    }
    for (name, bytes) in fixtures {
        // Encoded (0, 255, 128) and (255, 255, 128): a bright green, whose red
        // is outside sRGB, and a bright yellow.
        let (green, yellow) = ends(bytes);
        assert!(green[0] < 16 && green[1] > 235, "{name}: {green:?}");
        assert!(yellow[0] > 235 && yellow[1] > 200, "{name}: {yellow:?}");
        assert!(yellow[2] < 100, "{name}: {yellow:?}");
    }
}

#[test]
fn a_size_can_be_asked_for() {
    for (name, bytes) in [fixture!("lossless.webp"), fixture!("lossless.jxl")] {
        let picture = run(bytes, Some(32)).unwrap();
        assert_eq!((picture.width, picture.height), (32, 24), "{name}");
        let (mean, most) = difference(&picture, |x, y| colours(x, y, 32, 24));
        assert!(mean < 2.0 && most <= 5, "{name}: {mean} {most}");
        // Never larger than it is.
        let picture = run(bytes, Some(500)).unwrap();
        assert_eq!((picture.width, picture.height), FULL);
    }
    let (_, turned) = fixture!("rotated.jxl");
    let picture = run(turned, Some(32)).unwrap();
    assert_eq!((picture.width, picture.height), (24, 32));
}

#[test]
fn transparent_pixels_do_not_darken_a_scaled_picture() {
    let picture = RgbaPicture {
        width: 4,
        height: 1,
        pixels: [[200, 100, 50, 255], [0, 0, 0, 0], [0; 4], [0; 4]].concat(),
    };
    let scaled = scale::fit(picture, 2).unwrap();
    assert_eq!(scaled.pixels, [200, 100, 50, 128, 0, 0, 0, 0]);
}

#[test]
fn turns_move_every_corner() {
    use scale::Turn;
    // Two columns, three rows.
    let picture = |cells: [u8; 6], width, height| RgbaPicture {
        width,
        height,
        pixels: cells.iter().flat_map(|cell| [*cell; 4]).collect(),
    };
    let start = || picture([1, 2, 3, 4, 5, 6], 2, 3);
    for (turn, wanted) in [
        (Turn::Left, picture([2, 4, 6, 1, 3, 5], 3, 2)),
        (Turn::Right, picture([5, 3, 1, 6, 4, 2], 3, 2)),
        (Turn::Half, picture([6, 5, 4, 3, 2, 1], 2, 3)),
        (Turn::TopBottom, picture([5, 6, 3, 4, 1, 2], 2, 3)),
        (Turn::LeftRight, picture([2, 1, 4, 3, 6, 5], 2, 3)),
    ] {
        assert_eq!(scale::turn(&start(), turn).unwrap(), wanted, "{turn:?}");
    }
}

#[test]
fn formats_are_told_by_their_content() {
    let named = |bytes: &[u8], name: &str| recognise(bytes, OsStr::new(name));
    let of = |bytes: &[u8]| named(bytes, "");
    assert_eq!(of(b"\x89PNG\r\n\x1a\n"), Some(PictureFormat::Png));
    assert_eq!(of(b"\xff\xd8\xff\xe0"), Some(PictureFormat::Jpeg));
    assert_eq!(of(b"GIF89a"), Some(PictureFormat::Gif));
    assert_eq!(of(b"BM"), Some(PictureFormat::Bmp));
    assert_eq!(of(fixture!("lossy.webp").1), Some(PictureFormat::WebP));
    assert_eq!(of(b"RIFF\0\0\0\0WAVE"), None);
    assert_eq!(of(fixture!("8bit-420.avif").1), Some(PictureFormat::Avif));
    assert_eq!(
        of(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"),
        Some(PictureFormat::Heif)
    );
    assert_eq!(
        of(b"\0\0\0\x18ftypmif1\0\0\0\0mif1avif"),
        Some(PictureFormat::Avif)
    );
    assert_eq!(of(b"\0\0\0\x18ftypisom\0\0\0\0isomavc1"), None);
    assert_eq!(of(fixture!("lossless.jxl").1), Some(PictureFormat::JpegXl));
    assert_eq!(of(fixture!("from-jpeg.jxl").1), Some(PictureFormat::JpegXl));
    assert_eq!(of(b"<svg/>"), Some(PictureFormat::Svg));
    for tiff in [b"II*\0\x08\0\0\0\0\0", b"MM\0*\0\0\0\x08\0\0"] {
        assert_eq!(named(tiff, "a.tif"), Some(PictureFormat::Tiff));
        assert_eq!(named(tiff, "a.NEF"), None);
    }
    assert_eq!(of(b"II*\0\x10\0\0\0CR\x02\0"), None);
    let mut icon = vec![
        0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0, 40, 0, 0, 0, 22, 0, 0, 0,
    ];
    assert_eq!(of(&icon), Some(PictureFormat::Ico));
    icon[2] = 2;
    assert_eq!(of(&icon), Some(PictureFormat::Ico));
    icon[18] = 4;
    assert_eq!(of(&icon), None);
    assert_eq!(of(&[0; 64]), None);
    assert_eq!(of(b""), None);
}

#[test]
fn picture_names() {
    for name in [
        "a.png", "A.JXL", "b.avif", "c.HEIC", "d.svgz", "e.tiff", "f.ico", "g.cur",
    ] {
        assert!(is_picture_name(OsStr::new(name)), "{name}");
    }
    for name in ["png", "a.txt", "a.nef", "a.mp4", ".svg"] {
        assert!(!is_picture_name(OsStr::new(name)), "{name}");
    }
}

#[test]
fn a_cancelled_or_too_long_file_is_not_decoded() {
    let cancel = CancelToken::default();
    cancel.cancel();
    let (_, bytes) = fixture!("lossless.webp");
    assert_eq!(
        decode(bytes, PictureFormat::WebP, None, &cancel),
        Err(PictureError::Cancelled)
    );
    let long = vec![0; usize::try_from(MAX_FILE_BYTES).unwrap() + 1];
    assert_eq!(
        decode(&long, PictureFormat::WebP, None, &CancelToken::default()),
        Err(PictureError::FileTooLarge)
    );
}

#[test]
fn a_decoder_past_its_time_stops() {
    let control = Control {
        cancel: CancelToken::default(),
        deadline: Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
    };
    let jxl = jxl::decode(fixture!("lossy.jxl").1, &control).err();
    assert_eq!(jxl, Some(PictureError::TimedOut));
    let webp = webp::decode(fixture!("lossy.webp").1, &control).err();
    assert_eq!(webp, Some(PictureError::TimedOut));
    #[cfg(avif_decoder)]
    assert_eq!(
        avif::decode(fixture!("8bit-420.avif").1, &control).err(),
        Some(PictureError::TimedOut)
    );
}

#[test]
fn heic_is_left_to_the_system() {
    let header = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";
    assert!(!PictureFormat::Heif.is_decoded_here());
    assert!(matches!(
        run(header, None),
        Err(PictureError::Unsupported(_))
    ));
}

/// The Exif orientation turns a picture after it is scaled, unless the file
/// says in its own format how it stands.
#[test]
fn the_exif_orientation_turns_what_the_format_does_not() {
    let (_, webp) = fixture!("turned-6.webp");
    let turned = |bytes: &[u8], exif, edge| {
        let format = recognise(bytes, OsStr::new("")).unwrap();
        let picture = decode_with_exif(bytes, format, edge, &CancelToken::default(), exif).unwrap();
        (picture.width, picture.height)
    };
    assert_eq!(turned(webp, 1, None), (32, 48));
    assert_eq!(turned(webp, 6, None), (48, 32));
    assert_eq!(turned(webp, 6, Some(24)), (24, 16));
    assert_eq!(turned(webp, 9, None), (32, 48));
    let (_, jxl) = fixture!("rotated.jxl");
    assert_eq!(turned(jxl, 6, None), turned(jxl, 1, None));
    #[cfg(avif_decoder)]
    {
        let (_, plain) = fixture!("turned-6.avif");
        assert_eq!(turned(plain, 6, None), (48, 32));
        let (_, irot) = fixture!("turned-6-irot.avif");
        assert_eq!(turned(irot, 1, None), (48, 32));
        assert_eq!(turned(irot, 6, None), (48, 32));
    }
}

/// Each orientation on a picture of 3 by 2 pixels, numbered row by row.
#[test]
fn every_exif_orientation_has_its_turns() {
    let numbers =
        |picture: &RgbaPicture| -> Vec<u8> { picture.pixels.iter().step_by(4).copied().collect() };
    let stored = RgbaPicture {
        width: 3,
        height: 2,
        pixels: (0..6).flat_map(|n| [n, 0, 0, 255]).collect(),
    };
    let upright: [(u32, [u8; 6]); 8] = [
        (3, [0, 1, 2, 3, 4, 5]),
        (3, [2, 1, 0, 5, 4, 3]),
        (3, [5, 4, 3, 2, 1, 0]),
        (3, [3, 4, 5, 0, 1, 2]),
        (2, [0, 3, 1, 4, 2, 5]),
        (2, [3, 0, 4, 1, 5, 2]),
        (2, [5, 2, 4, 1, 3, 0]),
        (2, [2, 5, 1, 4, 0, 3]),
    ];
    for (orientation, (width, wanted)) in (1..).zip(upright) {
        let mut picture = stored.clone();
        for turn in scale::exif_turns(orientation) {
            picture = scale::turn(&picture, *turn).unwrap();
        }
        assert_eq!(picture.width, width, "{orientation}");
        assert_eq!(numbers(&picture), wanted, "{orientation}");
    }
}
