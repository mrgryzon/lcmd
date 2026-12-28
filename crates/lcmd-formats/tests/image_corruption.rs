//! Corruption tests of the picture decoders (`lcmd_formats::image`): damaged
//! copies of the fixtures (`fixtures/image/`, see its README), with bytes
//! replaced (also by "interesting" numbers in fields of 1, 2 and 4 bytes) and
//! the file cut short, are recognised and decoded, as a whole and as a
//! thumbnail. A case fails on a panic, on more than [`MAX_BYTES`] allocated at
//! the same time (the test process aborts with "memory allocation of N bytes
//! failed"; what libdav1d allocates is not counted) or on running too long.
//!
//! `LCMD_CORRUPTION_CASES=N` runs more cases than the default.

use std::alloc::System;
use std::ffi::OsStr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cap::Cap;
use lcmd_formats::image::{self, MAX_PIXELS, PictureError, PictureFormat, svg};
use lcmd_vfs::CancelToken;
use proptest::prelude::*;

/// Most bytes that may be allocated at the same time while a case runs: a
/// damaged size may still be one that is allowed (400 MB of pixels), and the
/// JPEG XL decoder has buffers of its own.
const MAX_BYTES: usize = 2 << 30;
/// The longest a case may take: the decoders give up after a minute.
const MAX_SECONDS: u64 = 75;

#[global_allocator]
static ALLOCATOR: Cap<System> = Cap::new(System, usize::MAX);

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bounded<T>(limit: usize, body: impl FnOnce() -> T) -> T {
    let base = ALLOCATOR.allocated();
    ALLOCATOR.set_limit(base + limit).unwrap();
    let started = Instant::now();
    let result = body();
    ALLOCATOR.set_limit(usize::MAX).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(MAX_SECONDS),
        "took {:?}",
        started.elapsed()
    );
    result
}

fn cases() -> ProptestConfig {
    let cases = std::env::var("LCMD_CORRUPTION_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(400);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

macro_rules! fixtures {
    ($($name:literal),+ $(,)?) => {
        &[$(include_bytes!(concat!("fixtures/image/", $name))),+]
    };
}

const WEBP: &[&[u8]] = fixtures![
    "lossy.webp",
    "lossless.webp",
    "lossy-alpha.webp",
    "lossless-alpha.webp",
    "animated.webp",
];
const JXL: &[&[u8]] = fixtures![
    "lossy.jxl",
    "lossless.jxl",
    "alpha.jxl",
    "gray.jxl",
    "from-jpeg.jxl",
    "rotated.jxl",
    "hdr-pq.jxl",
];
const AVIF: &[&[u8]] = fixtures![
    "8bit-420.avif",
    "8bit-422-limited.avif",
    "12bit-444.avif",
    "alpha.avif",
    "alpha-premultiplied.avif",
    "gray.avif",
    "grid.avif",
    "rotated.avif",
    "hdr-pq.avif",
    "lossless.avif",
];

/// One change: where (as a share of the file), and the bytes put there.
#[derive(Clone, Debug)]
struct Change {
    at: prop::sample::Index,
    bytes: Vec<u8>,
}

fn change() -> impl Strategy<Value = Change> {
    let number = prop::sample::select(vec![0_u32, 1, 0x7FFF_FFFF, 0x8000_0000, u32::MAX, 0x4000]);
    let bytes = prop_oneof![
        any::<u8>().prop_map(|byte| vec![byte]),
        (number, 1_usize..=4)
            .prop_map(|(number, count)| number.to_be_bytes()[4 - count..].to_vec()),
        prop::collection::vec(any::<u8>(), 1..8),
    ];
    (any::<prop::sample::Index>(), bytes).prop_map(|(at, bytes)| Change { at, bytes })
}

/// A damaged copy of one of the fixtures.
fn damaged(fixtures: &'static [&'static [u8]]) -> impl Strategy<Value = Vec<u8>> {
    (
        prop::sample::select(fixtures),
        prop::collection::vec(change(), 0..4),
        prop::option::weighted(0.3, any::<prop::sample::Index>()),
    )
        .prop_map(|(fixture, changes, cut)| {
            let mut bytes = fixture.to_vec();
            for change in changes {
                let at = change.at.index(bytes.len());
                for (to, from) in bytes[at..].iter_mut().zip(&change.bytes) {
                    *to = *from;
                }
            }
            if let Some(cut) = cut {
                bytes.truncate(cut.index(bytes.len()));
            }
            bytes
        })
}

fn exercise(bytes: &[u8], format: PictureFormat) {
    let _ = image::recognise(bytes, OsStr::new("a"));
    for edge in [None, Some(128)] {
        let result = bounded(MAX_BYTES, || {
            image::decode(bytes, format, edge, &CancelToken::default())
        });
        match result {
            Ok(picture) => {
                let pixels = u64::from(picture.width) * u64::from(picture.height);
                assert!(pixels > 0 && pixels <= MAX_PIXELS);
                assert_eq!(picture.pixels.len() as u64, pixels * 4);
                assert!(edge.is_none_or(|edge| picture.width.max(picture.height) <= edge));
            }
            // A deadline in a test means that a few bytes keep a decoder busy.
            Err(error) => assert_ne!(error, PictureError::TimedOut),
        }
    }
}

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn damaged_webp_is_contained(bytes in damaged(WEBP)) {
        let _serial = serial();
        exercise(&bytes, PictureFormat::WebP);
    }

    #[test]
    fn damaged_jpeg_xl_is_contained(bytes in damaged(JXL)) {
        let _serial = serial();
        exercise(&bytes, PictureFormat::JpegXl);
    }

    #[test]
    fn damaged_avif_is_contained(bytes in damaged(AVIF)) {
        let _serial = serial();
        exercise(&bytes, PictureFormat::Avif);
    }

    #[test]
    fn any_text_is_told_from_svg(text in "[<>!?\\-\\[\\]\"' a-z]{0,80}", tail in any::<Vec<u8>>()) {
        let mut bytes = text.into_bytes();
        bytes.extend(tail);
        let _ = svg::is_svg(&bytes, OsStr::new("a.svg"));
        let _ = svg::unpack(&bytes, &CancelToken::default());
    }
}

/// `file` with the first occurrence of `from` replaced.
fn patched(file: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let at = file
        .windows(from.len())
        .position(|window| window == from)
        .expect("the bytes are in the fixture");
    let mut file = file.to_vec();
    file[at..at + to.len()].copy_from_slice(to);
    file
}

/// Huge sizes in small files are refused before anything is allocated for them.
#[test]
fn huge_sizes_are_refused_without_allocating() {
    let _serial = serial();
    let decode = |bytes: &[u8], format| {
        bounded(8 << 20, || {
            image::decode(bytes, format, Some(128), &CancelToken::default())
        })
    };
    // An extended WebP header with a canvas of 16384 by 16384.
    let mut webp = include_bytes!("fixtures/image/lossy-alpha.webp").to_vec();
    webp[24..30].copy_from_slice(&[0xFF, 0x3F, 0, 0xFF, 0x3F, 0]);
    assert_eq!(
        decode(&webp, PictureFormat::WebP),
        Err(PictureError::TooLarge {
            width: 16384,
            height: 16384
        })
    );
    // JPEG XL: 2^18 by 2^18 pixels, in the header's longest size fields.
    let jxl = [
        0xFF, 0x0A, 0xF8, 0xFF, 0xFF, 0x7F, 0xFE, 0xFF, 0xFF, 0x1F, 0, 0, 0, 0, 0, 0,
    ];
    assert!(decode(&jxl, PictureFormat::JpegXl).is_err());
    if PictureFormat::Avif.is_decoded_here() {
        // The size property of an AVIF picture.
        let avif = patched(
            include_bytes!("fixtures/image/8bit-444.avif"),
            b"ispe\0\0\0\0\0\0\0\x40\0\0\0\x30",
            b"ispe\0\0\0\0\0\x01\0\0\0\x01\0\0",
        );
        assert_eq!(
            decode(&avif, PictureFormat::Avif),
            Err(PictureError::TooLarge {
                width: 65536,
                height: 65536
            })
        );
        // Of a grid, in its own layout.
        let grid = patched(
            include_bytes!("fixtures/image/grid.avif"),
            &[0, 0, 0, 1, 0, 128, 0, 64],
            &[0, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF],
        );
        assert!(matches!(
            decode(&grid, PictureFormat::Avif),
            Err(PictureError::TooLarge { .. })
        ));
    }
}

/// A frame of another size than the container says, and data that is not there.
#[test]
fn an_avif_that_contradicts_itself_is_damaged() {
    if !PictureFormat::Avif.is_decoded_here() {
        return;
    }
    let _serial = serial();
    let file = include_bytes!("fixtures/image/8bit-444.avif");
    let decode =
        |bytes: &[u8]| image::decode(bytes, PictureFormat::Avif, None, &CancelToken::default());
    let smaller = patched(
        file,
        b"ispe\0\0\0\0\0\0\0\x40\0\0\0\x30",
        b"ispe\0\0\0\0\0\0\0\x20\0\0\0\x30",
    );
    assert_eq!(decode(&smaller), Err(PictureError::Damaged));
    assert_eq!(decode(&file[..file.len() - 20]), Err(PictureError::Damaged));
    assert_eq!(
        decode(b""),
        Err(PictureError::Unsupported("the file has no still image"))
    );
}

/// Hidden frames repeated in the data of one picture must not keep libdav1d
/// busy: they are counted before it sees them.
#[test]
fn an_avif_with_many_frames_is_refused() {
    if !PictureFormat::Avif.is_decoded_here() {
        return;
    }
    let _serial = serial();
    let mut file = include_bytes!("fixtures/image/8bit-444.avif").to_vec();
    // The item's data reaches to the end of the file once its length is 0.
    let mdat = file
        .windows(4)
        .position(|window| window == b"mdat")
        .unwrap();
    let start = u32::try_from(mdat + 4).unwrap().to_be_bytes();
    let length = u32::try_from(file.len() - mdat - 4).unwrap().to_be_bytes();
    file = patched(&file, &[start, length].concat(), &[start, [0; 4]].concat());
    let picture =
        |file: &[u8]| image::decode(file, PictureFormat::Avif, None, &CancelToken::default());
    assert!(picture(&file).is_ok());
    // Frame headers of no bytes.
    file[mdat - 4..mdat].fill(0);
    file.extend([0x1A, 0].repeat(1000));
    assert_eq!(picture(&file), Err(PictureError::Damaged));
}
