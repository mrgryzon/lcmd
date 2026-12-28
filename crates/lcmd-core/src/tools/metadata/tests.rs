//! Fixtures are built byte by byte here (no committed media files).

#![allow(clippy::trivially_copy_pass_by_ref, clippy::decimal_bitwise_operands)]

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use exif::{Field, In, Rational, Tag, Value};
use proptest::prelude::*;

use super::*;

fn run(bytes: &[u8], name: &str) -> Option<Metadata> {
    extract(Cursor::new(bytes), name, &MetadataLimits::default()).expect("in-memory read")
}

fn text_of(metadata: &Metadata, key: &str) -> String {
    metadata
        .field(key)
        .unwrap_or_else(|| panic!("missing {key} in {metadata:#?}"))
        .value
        .display(crate::units::format_size)
}

// ---- builders ---------------------------------------------------------------

fn ascii(text: &str) -> Value {
    Value::Ascii(vec![text.as_bytes().to_vec()])
}

fn rational(num: u32, denom: u32) -> Rational {
    Rational { num, denom }
}

fn exif_fields(with_dimensions: bool) -> Vec<Field> {
    let field = |tag, value| Field {
        tag,
        ifd_num: In::PRIMARY,
        value,
    };
    let mut fields = vec![
        field(Tag::Make, ascii("Lcmd Optics")),
        field(Tag::Model, ascii("Test Cam 1")),
        field(Tag::LensModel, ascii("50 mm prime")),
        field(Tag::Software, ascii("lcmd test")),
        field(Tag::Orientation, Value::Short(vec![6])),
        field(Tag::DateTimeOriginal, ascii("2024:05:06 07:08:09")),
        field(Tag::OffsetTimeOriginal, ascii("+02:00")),
        field(Tag::ExposureTime, Value::Rational(vec![rational(1, 250)])),
        field(Tag::FNumber, Value::Rational(vec![rational(28, 10)])),
        field(Tag::PhotographicSensitivity, Value::Short(vec![200])),
        field(Tag::FocalLength, Value::Rational(vec![rational(50, 1)])),
        field(Tag::Flash, Value::Short(vec![1])),
        field(Tag::GPSLatitudeRef, ascii("N")),
        field(
            Tag::GPSLatitude,
            Value::Rational(vec![rational(48, 1), rational(51, 1), rational(2430, 100)]),
        ),
        field(Tag::GPSLongitudeRef, ascii("W")),
        field(
            Tag::GPSLongitude,
            Value::Rational(vec![rational(2, 1), rational(21, 1), rational(0, 1)]),
        ),
        field(Tag::GPSAltitudeRef, Value::Byte(vec![0])),
        field(Tag::GPSAltitude, Value::Rational(vec![rational(35, 1)])),
    ];
    if with_dimensions {
        fields.push(field(Tag::ImageWidth, Value::Long(vec![3])));
        fields.push(field(Tag::ImageLength, Value::Long(vec![2])));
        fields.push(field(Tag::BitsPerSample, Value::Short(vec![8])));
    }
    fields
}

fn exif_tiff(with_dimensions: bool, little_endian: bool) -> Vec<u8> {
    let fields = exif_fields(with_dimensions);
    let mut writer = exif::experimental::Writer::new();
    for field in &fields {
        writer.push_field(field);
    }
    let mut out = Cursor::new(Vec::new());
    writer.write(&mut out, little_endian).expect("write exif");
    out.into_inner()
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
    out
}

fn png(with_exif: bool) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&4_u32.to_be_bytes());
    ihdr.extend_from_slice(&3_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend(png_chunk(b"IHDR", &ihdr));
    if with_exif {
        out.extend(png_chunk(b"eXIf", &exif_tiff(false, false)));
    }
    out.extend(png_chunk(
        b"IDAT",
        &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
    ));
    out.extend(png_chunk(b"IEND", &[]));
    out
}

fn jpeg() -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    let tiff = exif_tiff(false, true);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&u16::try_from(tiff.len() + 8).unwrap().to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    // SOF2 (progressive), 8 bits, 2 × 3, three components.
    out.extend_from_slice(&[0xFF, 0xC2, 0, 17, 8, 0, 2, 0, 3, 3]);
    out.extend_from_slice(&[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn gif() -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&10_u16.to_le_bytes());
    out.extend_from_slice(&20_u16.to_le_bytes());
    out.extend_from_slice(&[0xF7, 0, 0]);
    out.extend(std::iter::repeat_n(0, 256 * 3));
    out.push(0x3B);
    out
}

fn bmp() -> Vec<u8> {
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&66_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&54_u32.to_le_bytes());
    out.extend_from_slice(&40_u32.to_le_bytes());
    out.extend_from_slice(&2_i32.to_le_bytes());
    out.extend_from_slice(&2_i32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&24_u16.to_le_bytes());
    out.extend(std::iter::repeat_n(0, 24 + 12));
    out
}

fn riff(form: &[u8; 4], chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body = form.to_vec();
    for (kind, data) in chunks {
        body.extend_from_slice(*kind);
        body.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        body.extend_from_slice(data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    out.extend(body);
    out
}

fn webp_lossless() -> Vec<u8> {
    // 14-bit width - 1 and height - 1 after the 0x2F signature.
    let bits: u32 = 4 | (6 << 14);
    let mut data = vec![0x2F];
    data.extend_from_slice(&bits.to_le_bytes());
    riff(b"WEBP", &[(b"VP8L", data)])
}

fn webp_extended() -> Vec<u8> {
    let mut vp8x = vec![0x08 | 0x10, 0, 0, 0];
    vp8x.extend_from_slice(&99_u32.to_le_bytes()[..3]);
    vp8x.extend_from_slice(&49_u32.to_le_bytes()[..3]);
    riff(
        b"WEBP",
        &[(b"VP8X", vp8x), (b"EXIF", exif_tiff(false, true))],
    )
}

fn ico() -> Vec<u8> {
    let mut out = vec![0, 0, 1, 0, 1, 0];
    out.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
    out.extend_from_slice(&40_u32.to_le_bytes());
    out.extend_from_slice(&22_u32.to_le_bytes());
    out.extend(std::iter::repeat_n(0, 40));
    out
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

/// A JPEG XL picture, bare or in its container.
fn jpeg_xl(container: bool) -> Vec<u8> {
    if container {
        include_bytes!("../../../../lcmd-formats/tests/fixtures/image/from-jpeg.jxl").to_vec()
    } else {
        include_bytes!("../../../../lcmd-formats/tests/fixtures/image/lossless.jxl").to_vec()
    }
}

fn heif(brand: &[u8; 4]) -> Vec<u8> {
    let mut ftyp = brand.to_vec();
    ftyp.extend_from_slice(&0_u32.to_be_bytes());
    ftyp.extend_from_slice(b"mif1");
    ftyp.extend_from_slice(brand);
    let mut ispe = 0_u32.to_be_bytes().to_vec();
    ispe.extend_from_slice(&640_u32.to_be_bytes());
    ispe.extend_from_slice(&480_u32.to_be_bytes());
    let ipco = mp4_box(b"ipco", &mp4_box(b"ispe", &ispe));
    let iprp = mp4_box(b"iprp", &ipco);
    let mut meta = 0_u32.to_be_bytes().to_vec();
    meta.extend(iprp);
    let mut out = mp4_box(b"ftyp", &ftyp);
    out.extend(mp4_box(b"meta", &meta));
    out
}

fn full_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 0];
    data.extend_from_slice(payload);
    mp4_box(kind, &data)
}

fn mp4_track(
    handler: &[u8; 4],
    timescale: u32,
    entry: &[u8],
    stts: Option<(u32, u32)>,
    dims: (u32, u32),
) -> Vec<u8> {
    let mut tkhd = vec![0; 20 + 8 + 8 + 36];
    tkhd.extend_from_slice(&(dims.0 << 16).to_be_bytes());
    tkhd.extend_from_slice(&(dims.1 << 16).to_be_bytes());
    let mut mdhd = vec![0; 8];
    mdhd.extend_from_slice(&timescale.to_be_bytes());
    mdhd.extend_from_slice(&(timescale * 5).to_be_bytes());
    mdhd.extend_from_slice(&[0, 0, 0, 0]);
    let mut hdlr = vec![0; 4];
    hdlr.extend_from_slice(handler);
    hdlr.extend(vec![0; 13]);
    let mut stsd = 1_u32.to_be_bytes().to_vec();
    stsd.extend(mp4_box(&entry[..4].try_into().unwrap(), &entry[4..]));
    let mut stbl = full_box(b"stsd", &stsd);
    if let Some((count, delta)) = stts {
        let mut data = 1_u32.to_be_bytes().to_vec();
        data.extend_from_slice(&count.to_be_bytes());
        data.extend_from_slice(&delta.to_be_bytes());
        stbl.extend(full_box(b"stts", &data));
    }
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl));
    let mut mdia = full_box(b"mdhd", &mdhd);
    mdia.extend(full_box(b"hdlr", &hdlr));
    mdia.extend(minf);
    let mut trak = full_box(b"tkhd", &tkhd);
    trak.extend(mp4_box(b"mdia", &mdia));
    mp4_box(b"trak", &trak)
}

fn video_entry(width: u16, height: u16) -> Vec<u8> {
    let mut entry = b"avc1".to_vec();
    entry.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    entry.extend(vec![0; 16]);
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.extend(vec![0; 50]);
    entry
}

fn audio_entry(channels: u16, rate: u32) -> Vec<u8> {
    let mut entry = b"mp4a".to_vec();
    entry.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    entry.extend(vec![0; 8]);
    entry.extend_from_slice(&channels.to_be_bytes());
    entry.extend_from_slice(&16_u16.to_be_bytes());
    entry.extend_from_slice(&[0, 0, 0, 0]);
    entry.extend_from_slice(&(rate << 16).to_be_bytes());
    entry
}

fn mp4(brand: &[u8; 4], video: bool, trailer: &[u8]) -> Vec<u8> {
    let mut ftyp = brand.to_vec();
    ftyp.extend_from_slice(&512_u32.to_be_bytes());
    ftyp.extend_from_slice(b"isommp41");
    let mut mvhd = vec![0; 8];
    mvhd.extend_from_slice(&1000_u32.to_be_bytes());
    mvhd.extend_from_slice(&5000_u32.to_be_bytes());
    mvhd.extend(vec![0; 80]);
    let mut moov = full_box(b"mvhd", &mvhd);
    if video {
        moov.extend(mp4_track(
            b"vide",
            30_000,
            &video_entry(1920, 1088),
            Some((150, 1001)),
            (1920, 1080),
        ));
    }
    moov.extend(mp4_track(
        b"soun",
        48_000,
        &audio_entry(2, 48_000),
        None,
        (0, 0),
    ));
    let mut out = mp4_box(b"ftyp", &ftyp);
    out.extend(mp4_box(b"moov", &moov));
    out.extend_from_slice(trailer);
    out
}

/// The MP4 fixture with video and audio, for `video_tests`.
pub(super) fn mp4_fixture() -> Vec<u8> {
    mp4(b"isom", true, &[])
}

fn wav() -> Vec<u8> {
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&1_u16.to_le_bytes());
    fmt.extend_from_slice(&2_u16.to_le_bytes());
    fmt.extend_from_slice(&44_100_u32.to_le_bytes());
    fmt.extend_from_slice(&176_400_u32.to_le_bytes());
    fmt.extend_from_slice(&4_u16.to_le_bytes());
    fmt.extend_from_slice(&16_u16.to_le_bytes());
    let mut info = b"INFO".to_vec();
    for (id, text) in [(b"INAM", "Wave title\0"), (b"IART", "Wave artist\0")] {
        info.extend_from_slice(id);
        info.extend_from_slice(&u32::try_from(text.len()).unwrap().to_le_bytes());
        info.extend_from_slice(text.as_bytes());
        if text.len() % 2 == 1 {
            info.push(0);
        }
    }
    riff(
        b"WAVE",
        &[(b"fmt ", fmt), (b"data", vec![0; 17_640]), (b"LIST", info)],
    )
}

fn flac() -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(&[0, 0, 0, 34]);
    out.extend_from_slice(&4096_u16.to_be_bytes());
    out.extend_from_slice(&4096_u16.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let packed: u64 = (44_100 << 44) | (1 << 41) | (15 << 36) | 88_200;
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0; 16]);
    let mut comment = Vec::new();
    comment.extend_from_slice(&4_u32.to_le_bytes());
    comment.extend_from_slice(b"lcmd");
    let entries = [
        "TITLE=Flac title",
        "ARTIST=Someone",
        "ALBUM=Test album",
        "ALBUMARTIST=Various",
        "DATE=2021",
        "TRACKNUMBER=3",
        "TRACKTOTAL=12",
        "GENRE=Test",
    ];
    comment.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_le_bytes());
    for entry in entries {
        comment.extend_from_slice(&u32::try_from(entry.len()).unwrap().to_le_bytes());
        comment.extend_from_slice(entry.as_bytes());
    }
    let len = u32::try_from(comment.len()).unwrap().to_be_bytes();
    out.extend_from_slice(&[0x84, len[1], len[2], len[3]]);
    out.extend(comment);
    // One fake frame header so the stream is not empty.
    out.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x18, 0, 0]);
    out.extend(vec![0; 64]);
    out
}

fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a.png", png(true)),
        ("a.jpg", jpeg()),
        ("a.gif", gif()),
        ("a.bmp", bmp()),
        ("a.webp", webp_lossless()),
        ("b.webp", webp_extended()),
        ("a.ico", ico()),
        ("a.tif", exif_tiff(true, false)),
        ("a.heic", heif(b"heic")),
        ("a.avif", heif(b"avif")),
        ("a.jxl", jpeg_xl(false)),
        ("b.jxl", jpeg_xl(true)),
        ("a.mp4", mp4(b"isom", true, &[])),
        ("a.m4a", mp4(b"M4A ", false, &[])),
        ("a.wav", wav()),
        ("a.flac", flac()),
        ("a.txt", b"one\r\ntwo\r\nthree longest\r\n".to_vec()),
        ("a.pdf", b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n1 0 obj\n".to_vec()),
    ]
}

// ---- images -----------------------------------------------------------------

#[test]
fn png_reports_dimensions_colour_and_exif() {
    let metadata = run(&png(true), "x.png").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Image);
    assert_eq!(text_of(&metadata, "image.format"), "PNG");
    assert_eq!(text_of(&metadata, "image.dimensions"), "4 × 3");
    assert_eq!(text_of(&metadata, "image.colour"), "RGB with alpha");
    assert_eq!(text_of(&metadata, "image.bit_depth"), "8");
    assert_eq!(text_of(&metadata, "camera.model"), "Test Cam 1");
}

#[test]
fn jpeg_reports_exif_fields() {
    let metadata = run(&jpeg(), "photo.jpg").unwrap();
    assert_eq!(text_of(&metadata, "image.format"), "JPEG");
    assert_eq!(text_of(&metadata, "image.dimensions"), "3 × 2");
    assert_eq!(text_of(&metadata, "image.colour"), "Color");
    assert_eq!(text_of(&metadata, "image.encoding"), "Progressive");
    assert_eq!(text_of(&metadata, "camera.make"), "Lcmd Optics");
    assert_eq!(text_of(&metadata, "camera.model"), "Test Cam 1");
    assert_eq!(text_of(&metadata, "camera.lens"), "50 mm prime");
    assert_eq!(
        text_of(&metadata, "camera.date_taken"),
        "2024-05-06 07:08:09 +02:00"
    );
    assert_eq!(text_of(&metadata, "camera.exposure_time"), "1/250 s");
    assert_eq!(text_of(&metadata, "camera.f_number"), "f/2.8");
    assert_eq!(text_of(&metadata, "camera.iso"), "200");
    assert_eq!(text_of(&metadata, "camera.focal_length"), "50 mm");
    assert_eq!(text_of(&metadata, "camera.flash"), "Fired");
    assert_eq!(
        text_of(&metadata, "camera.orientation"),
        "Rotated 90° clockwise"
    );
    assert_eq!(
        text_of(&metadata, "camera.gps"),
        "48.856750° N, 2.350000° W, 35 m"
    );
    assert_eq!(text_of(&metadata, "camera.software"), "lcmd test");
    let camera = metadata.group("Camera").unwrap();
    assert!(camera.fields.iter().all(|field| !field.label.is_empty()));
}

#[test]
fn other_image_formats_report_dimensions() {
    let cases: [(&str, Vec<u8>, &str, &str); 10] = [
        ("a.gif", gif(), "GIF", "10 × 20"),
        ("a.bmp", bmp(), "BMP", "2 × 2"),
        ("a.webp", webp_lossless(), "WebP", "5 × 7"),
        ("b.webp", webp_extended(), "WebP", "100 × 50"),
        ("a.ico", ico(), "ICO", "16 × 16"),
        ("a.tif", exif_tiff(true, false), "TIFF", "3 × 2"),
        ("a.heic", heif(b"heic"), "HEIC", "640 × 480"),
        ("a.avif", heif(b"avif"), "AVIF", "640 × 480"),
        ("a.jxl", jpeg_xl(false), "JPEG XL", "64 × 48"),
        ("b.jxl", jpeg_xl(true), "JPEG XL", "64 × 48"),
    ];
    for (name, bytes, format, dimensions) in cases {
        let metadata = run(&bytes, name).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(metadata.kind, MetadataKind::Image, "{name}");
        assert_eq!(text_of(&metadata, "image.format"), format, "{name}");
        assert_eq!(text_of(&metadata, "image.dimensions"), dimensions, "{name}");
    }
    let gif = run(&gif(), "a.gif").unwrap();
    assert_eq!(text_of(&gif, "image.palette"), "256");
    let bmp = run(&bmp(), "a.bmp").unwrap();
    assert_eq!(text_of(&bmp, "image.bit_depth"), "24");
    let webp = run(&webp_lossless(), "a.webp").unwrap();
    assert_eq!(text_of(&webp, "image.compression"), "Lossless");
    let webp = run(&webp_extended(), "b.webp").unwrap();
    assert_eq!(text_of(&webp, "image.alpha"), "Yes");
    assert_eq!(text_of(&webp, "camera.model"), "Test Cam 1");
    let tiff = run(&exif_tiff(true, false), "a.tif").unwrap();
    assert_eq!(text_of(&tiff, "image.bit_depth"), "8");
    assert_eq!(text_of(&tiff, "camera.make"), "Lcmd Optics");
}

#[test]
fn magic_bytes_win_over_the_extension() {
    let metadata = run(&png(false), "misnamed.txt").unwrap();
    assert_eq!(text_of(&metadata, "image.format"), "PNG");
    assert!(metadata.group("Camera").is_none());
}

// ---- audio and video --------------------------------------------------------

#[test]
fn wav_reports_properties_and_info_tags() {
    let metadata = run(&wav(), "a.wav").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Audio);
    assert_eq!(text_of(&metadata, "audio.format"), "WAV");
    assert_eq!(text_of(&metadata, "audio.sample_rate"), "44.1 kHz");
    assert_eq!(text_of(&metadata, "audio.channels"), "Stereo");
    assert_eq!(text_of(&metadata, "audio.bit_depth"), "16");
    assert_eq!(text_of(&metadata, "audio.duration"), "0.1 s");
    assert_eq!(text_of(&metadata, "audio.bitrate"), "1411 kbit/s");
    assert_eq!(text_of(&metadata, "tags.title"), "Wave title");
    assert_eq!(text_of(&metadata, "tags.artist"), "Wave artist");
}

#[test]
fn flac_reports_vorbis_comments() {
    let metadata = run(&flac(), "a.flac").unwrap();
    assert_eq!(text_of(&metadata, "audio.format"), "FLAC");
    assert_eq!(text_of(&metadata, "audio.sample_rate"), "44.1 kHz");
    assert_eq!(text_of(&metadata, "audio.channels"), "Stereo");
    assert_eq!(text_of(&metadata, "audio.bit_depth"), "16");
    assert_eq!(text_of(&metadata, "audio.duration"), "0:02");
    assert_eq!(text_of(&metadata, "tags.title"), "Flac title");
    assert_eq!(text_of(&metadata, "tags.artist"), "Someone");
    assert_eq!(text_of(&metadata, "tags.album"), "Test album");
    assert_eq!(text_of(&metadata, "tags.album_artist"), "Various");
    assert_eq!(text_of(&metadata, "tags.date"), "2021");
    assert_eq!(text_of(&metadata, "tags.track"), "3 of 12");
    assert_eq!(text_of(&metadata, "tags.genre"), "Test");
}

#[test]
fn mp4_reports_video_and_audio_tracks() {
    let metadata = run(&mp4(b"isom", true, &[]), "clip.mp4").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Video);
    assert_eq!(text_of(&metadata, "general.format"), "MP4");
    assert_eq!(text_of(&metadata, "general.duration"), "0:05");
    assert_eq!(text_of(&metadata, "video.dimensions"), "1920 × 1080");
    assert_eq!(text_of(&metadata, "video.frame_rate"), "29.97 fps");
    assert_eq!(text_of(&metadata, "video.codec"), "H.264 (AVC)");
    assert_eq!(text_of(&metadata, "audio.codec"), "AAC");
    assert_eq!(text_of(&metadata, "audio.sample_rate"), "48 kHz");
    assert_eq!(text_of(&metadata, "audio.channels"), "Stereo");
    let quicktime = run(&mp4(b"qt  ", true, &[]), "clip.mov").unwrap();
    assert_eq!(text_of(&quicktime, "general.format"), "QuickTime");
}

#[test]
fn mp4_without_video_is_audio() {
    let metadata = run(&mp4(b"M4A ", false, &[]), "song.m4a").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Audio);
    assert_eq!(text_of(&metadata, "audio.format"), "MPEG-4 audio");
    assert_eq!(text_of(&metadata, "audio.codec"), "AAC");
}

// ---- text and others --------------------------------------------------------

#[test]
fn text_statistics() {
    let metadata = run(b"one\r\ntwo\r\nthree longest\r\n", "a.txt").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Text);
    assert_eq!(text_of(&metadata, "text.encoding"), "UTF-8");
    assert_eq!(text_of(&metadata, "text.lines"), "3");
    assert_eq!(text_of(&metadata, "text.longest_line"), "13");
    assert_eq!(text_of(&metadata, "text.line_endings"), "CRLF (Windows)");
    assert!(metadata.field("text.scanned").is_none());

    let mixed = run("a\nb\r\nčć".as_bytes(), "a").unwrap();
    assert_eq!(text_of(&mixed, "text.lines"), "3");
    assert_eq!(text_of(&mixed, "text.line_endings"), "Mixed");

    let latin1 = run(b"Gr\xfc\xdfe aus K\xf6ln, sch\xf6n\n", "a.txt").unwrap();
    assert_eq!(text_of(&latin1, "text.encoding"), "windows-1252");
    assert_eq!(text_of(&latin1, "text.longest_line"), "21");

    let mut utf16 = vec![0xFF, 0xFE];
    for unit in "hi\nthere".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let utf16 = run(&utf16, "a.txt").unwrap();
    assert_eq!(
        text_of(&utf16, "text.encoding"),
        "UTF-16LE (with byte order mark)"
    );
    assert_eq!(text_of(&utf16, "text.lines"), "2");
    assert_eq!(text_of(&utf16, "text.line_endings"), "LF (Unix)");
}

#[test]
fn text_scan_is_limited() {
    let data = "abc\n".repeat(1000);
    let limits = MetadataLimits {
        max_text_scan_bytes: 400,
        ..MetadataLimits::default()
    };
    let metadata = extract(Cursor::new(data.as_bytes()), "a.txt", &limits)
        .unwrap()
        .unwrap();
    assert_eq!(text_of(&metadata, "text.lines"), "100");
    assert_eq!(
        metadata
            .field("text.scanned")
            .unwrap()
            .value
            .display(|bytes| format!("{bytes} bytes")),
        "400 bytes"
    );
}

#[test]
fn unknown_binary_empty_and_archives_have_no_metadata() {
    assert_eq!(run(b"", "a.txt"), None);
    assert_eq!(run(&[0, 1, 2, 3, 0, 0, 7, 9], "a.bin"), None);
    assert_eq!(run(b"PK\x03\x04rest of a zip", "a.zip"), None);
    assert_eq!(run(&[0x1A, 0x45, 0xDF, 0xA3, 1, 2], "a.mkv"), None);
}

#[test]
fn pdf_reports_its_version() {
    let metadata = run(b"%PDF-1.7\n", "a.pdf").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Document);
    assert_eq!(text_of(&metadata, "document.version"), "1.7");
}

#[test]
fn extract_path_reads_files_and_skips_folders() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.gif");
    std::fs::write(&path, gif()).unwrap();
    let metadata = extract_path(&path, &MetadataLimits::default())
        .unwrap()
        .unwrap();
    assert_eq!(text_of(&metadata, "image.dimensions"), "10 × 20");
    assert_eq!(
        extract_path(dir.path(), &MetadataLimits::default()).unwrap(),
        None
    );
    assert!(extract_path(&dir.path().join("missing"), &MetadataLimits::default()).is_err());
}

#[test]
fn values_display() {
    let size = |bytes: u64| format!("{bytes} B");
    let show = |value: MetadataValue| value.display(size);
    assert_eq!(show(MetadataValue::Size(10)), "10 B");
    assert_eq!(
        show(MetadataValue::Duration(Duration::from_secs(3725))),
        "1:02:05"
    );
    assert_eq!(
        show(MetadataValue::Duration(Duration::from_millis(450))),
        "0.45 s"
    );
    assert_eq!(
        show(MetadataValue::ExposureTime { num: 10, den: 2500 }),
        "1/250 s"
    );
    assert_eq!(
        show(MetadataValue::ExposureTime { num: 5, den: 2 }),
        "2.5 s"
    );
    assert_eq!(show(MetadataValue::ExposureTime { num: 1, den: 0 }), "?");
    assert_eq!(show(MetadataValue::SampleRate(22_050)), "22.05 kHz");
    assert_eq!(show(MetadataValue::Bitrate(320_000)), "320 kbit/s");
    assert_eq!(show(MetadataValue::FrameRate(25.0)), "25 fps");
    assert_eq!(
        show(MetadataValue::FrameRate(24_000.0 / 1001.0)),
        "23.976 fps"
    );
    assert_eq!(show(MetadataValue::Channels(1)), "Mono");
    assert_eq!(show(MetadataValue::Channels(6)), "5.1");
    assert_eq!(show(MetadataValue::Channels(8)), "7.1");
    assert_eq!(show(MetadataValue::Channels(3)), "3 channels");
    assert_eq!(show(MetadataValue::Float(f64::NAN)), "?");
    assert_eq!(
        show(MetadataValue::DateTime(MetadataDateTime {
            year: 2020,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
            offset: Some(-90),
        })),
        "2020-01-02 03:04:05 -01:30"
    );
}

// ---- robustness -------------------------------------------------------------

/// A virtual file of `len` bytes: `header`, then zeros. Counts bytes read.
struct Sparse {
    header: Vec<u8>,
    len: u64,
    pos: u64,
    read: Arc<AtomicU64>,
}

impl Read for Sparse {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(self.pos);
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        for (i, byte) in buf[..n].iter_mut().enumerate() {
            let at = self.pos + i as u64;
            *byte = usize::try_from(at)
                .ok()
                .and_then(|at| self.header.get(at))
                .copied()
                .unwrap_or(0);
        }
        self.pos += n as u64;
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        self.pos = target.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

#[test]
fn huge_declared_sizes_are_neither_read_nor_allocated() {
    let mut id3 = b"ID3\x04\x00\x00".to_vec();
    id3.extend_from_slice(&[0x7F, 0x7F, 0x7F, 0x7F]);
    id3.extend_from_slice(b"TIT2\x7F\x7F\x7F\x7F\x00\x00");
    let mut wav = riff(b"WAVE", &[]);
    wav.extend_from_slice(b"LIST");
    wav.extend_from_slice(&u32::MAX.to_le_bytes());
    wav.extend_from_slice(b"INFOINAM");
    wav.extend_from_slice(&u32::MAX.to_le_bytes());
    let mut mdat = vec![0, 0, 0, 1];
    mdat.extend_from_slice(b"mdat");
    mdat.extend_from_slice(&(1_u64 << 62).to_be_bytes());
    let mut huge_stts = mp4(b"isom", true, &mdat);
    // Claim four billion stts entries in the video track.
    let at = huge_stts
        .windows(4)
        .position(|window| window == b"stts")
        .unwrap();
    huge_stts[at + 8..at + 12].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut png_huge = png(false);
    png_huge.truncate(33);
    png_huge.extend_from_slice(&0x7FFF_FFFF_u32.to_be_bytes());
    png_huge.extend_from_slice(b"eXIf");
    let mut tiff_huge = b"MM\0*".to_vec();
    tiff_huge.extend_from_slice(&8_u32.to_be_bytes());
    tiff_huge.extend_from_slice(&0xFFFF_u16.to_be_bytes());
    let cases: [(&str, Vec<u8>); 7] = [
        ("a.mp3", id3),
        ("a.wav", wav),
        ("a.mp4", huge_stts),
        ("a.png", png_huge),
        ("a.tif", tiff_huge),
        ("a.flac", flac()),
        ("a.txt", b"text, then a lot of zeros".to_vec()),
    ];
    let limits = MetadataLimits {
        max_read_bytes: 2 * 1024 * 1024,
        ..MetadataLimits::default()
    };
    for (name, header) in cases {
        let read = Arc::new(AtomicU64::new(0));
        let source = Sparse {
            header,
            len: 1 << 40,
            pos: 0,
            read: Arc::clone(&read),
        };
        let started = Instant::now();
        let _ = extract(source, name, &limits).unwrap();
        assert!(
            read.load(Ordering::Relaxed) <= limits.max_read_bytes,
            "{name} read {} bytes",
            read.load(Ordering::Relaxed)
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{name} took {:?}",
            started.elapsed()
        );
    }
}

#[test]
fn read_errors_are_reported() {
    struct Failing;
    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("disk on fire"))
        }
    }
    impl Seek for Failing {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }
    assert!(matches!(
        extract(Failing, "a.png", &MetadataLimits::default()),
        Err(MetadataError::Io(_))
    ));
}

#[test]
fn mp4_largesize_header_past_the_parent_end_stops_the_walk() {
    // moov of total size 18: its 10-byte body starts a child with a 64-bit
    // size, whose 16-byte header would end past the moov.
    let mut ftyp = b"isom".to_vec();
    ftyp.extend_from_slice(&0_u32.to_be_bytes());
    let mut data = mp4_box(b"ftyp", &ftyp);
    data.extend_from_slice(&18_u32.to_be_bytes());
    data.extend_from_slice(b"moov");
    data.extend_from_slice(&1_u32.to_be_bytes());
    data.extend_from_slice(b"mvhd");
    data.extend_from_slice(&16_u64.to_be_bytes());
    data.extend(mp4_box(b"free", &[0; 32]));
    let metadata = run(&data, "a.mp4").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Video);
    assert!(metadata.field("general.duration").is_none());
}

#[test]
fn mp4_child_bigger_than_its_parent_is_clamped() {
    // A trak claiming more than the moov holds, and a box whose declared size
    // is smaller than its header.
    let mut data = mp4(b"isom", true, &[]);
    let at = data
        .windows(4)
        .position(|window| window == b"trak")
        .unwrap();
    data[at - 4..at].copy_from_slice(&u32::MAX.to_be_bytes());
    let _ = run(&data, "a.mp4").unwrap();
    let mut data = mp4(b"isom", true, &[]);
    let at = data
        .windows(4)
        .position(|window| window == b"mvhd")
        .unwrap();
    data[at - 4..at].copy_from_slice(&3_u32.to_be_bytes());
    let _ = run(&data, "a.mp4").unwrap();
}

#[test]
fn huge_bitrate_displays_without_overflow() {
    let text = MetadataValue::Bitrate(u64::MAX).display(|_| String::new());
    assert!(text.ends_with(" kbit/s"));
}

#[cfg(target_os = "linux")]
#[test]
fn fifos_are_opened_without_blocking_and_skipped() {
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("pipe.mp3");
    mknodat(CWD, &fifo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    // Without O_NONBLOCK this open would wait for a writer forever.
    let file = open_nonblocking(&fifo).unwrap();
    assert!(!file.metadata().unwrap().is_file());
    assert_eq!(
        extract_path(&fifo, &MetadataLimits::default()).unwrap(),
        None
    );
}

/// A box cut off by the end of `moov` with a box of size 0 across that end:
/// `lofty` 0.26 subtracts past zero there.
#[test]
fn boxes_nested_thousands_deep_do_not_overflow_the_stack() {
    let names = [b"ilst", b"meta", b"udta", b"moov"];
    let mut inner = Vec::new();
    for depth in 0..8000 {
        let name = names[depth % names.len()];
        if name == b"meta" {
            // Its version.
            inner.splice(0..0, [0; 4]);
        }
        let mut header = u32::try_from(inner.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        header.extend_from_slice(name);
        inner.splice(0..0, header);
    }
    let mut ftyp = b"M4A ".to_vec();
    ftyp.extend_from_slice(&0_u32.to_be_bytes());
    let mut data = mp4_box(b"ftyp", &ftyp);
    data.extend(inner);
    // A small stack, as other threads may have.
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            check_no_panic(&data, "a.m4a");
            check_no_panic(&data, "a.mp4");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn a_box_header_across_the_end_of_moov_does_not_panic() {
    let mut data = mp4_box(b"ftyp", b"isom\0\0\0\0");
    // `moov` ends five bytes into the header its `trak` claims to hold.
    data.extend_from_slice(b"\0\0\0\x15moov\0\0\0\x15trak\0\0\0\0free");
    check_no_panic(&data, "a.mp4");
    check_no_panic(&data, "a.m4a");
}

/// A box tree for the walker fuzz test: kind, payload or children, and how
/// the size field is written.
#[derive(Clone, Debug)]
enum SizeField {
    Exact,
    Zero,
    Large(u64),
    Value(u32),
    Delta(i8),
}

#[derive(Clone, Debug)]
struct FuzzBox {
    kind: [u8; 4],
    size: SizeField,
    payload: Vec<u8>,
    children: Vec<FuzzBox>,
}

impl FuzzBox {
    fn bytes(&self) -> Vec<u8> {
        let mut body = self.payload.clone();
        for child in &self.children {
            body.extend(child.bytes());
        }
        let exact = u32::try_from(body.len() + 8).unwrap();
        let mut out = Vec::new();
        match self.size {
            SizeField::Exact => out.extend_from_slice(&exact.to_be_bytes()),
            SizeField::Zero => out.extend_from_slice(&0_u32.to_be_bytes()),
            SizeField::Value(size) => out.extend_from_slice(&size.to_be_bytes()),
            SizeField::Delta(delta) => {
                out.extend_from_slice(&exact.saturating_add_signed(delta.into()).to_be_bytes());
            }
            SizeField::Large(_) => out.extend_from_slice(&1_u32.to_be_bytes()),
        }
        out.extend_from_slice(&self.kind);
        if let SizeField::Large(size) = self.size {
            out.extend_from_slice(&size.to_be_bytes());
        }
        out.extend(body);
        out
    }
}

fn fuzz_box() -> impl Strategy<Value = FuzzBox> {
    let kinds = vec![
        *b"moov", *b"trak", *b"mdia", *b"minf", *b"stbl", *b"mvhd", *b"tkhd", *b"mdhd", *b"hdlr",
        *b"stsd", *b"stts", *b"free",
    ];
    let size = prop_oneof![
        4 => Just(SizeField::Exact),
        1 => Just(SizeField::Zero),
        1 => prop_oneof![Just(0_u64), Just(8), Just(16), Just(u64::MAX), any::<u64>()].prop_map(SizeField::Large),
        1 => prop_oneof![Just(1_u32), Just(7), Just(8), Just(u32::MAX), any::<u32>()].prop_map(SizeField::Value),
        2 => any::<i8>().prop_map(SizeField::Delta),
    ];
    let leaf = (
        prop::sample::select(kinds.clone()),
        size.clone(),
        prop::collection::vec(any::<u8>(), 0..48),
    )
        .prop_map(|(kind, size, payload)| FuzzBox {
            kind,
            size,
            payload,
            children: Vec::new(),
        });
    leaf.prop_recursive(5, 48, 4, move |inner| {
        (
            prop::sample::select(kinds.clone()),
            size.clone(),
            prop::collection::vec(inner, 0..4),
        )
            .prop_map(|(kind, size, children)| FuzzBox {
                kind,
                size,
                payload: Vec::new(),
                children,
            })
    })
}

fn check_no_panic(bytes: &[u8], name: &str) {
    let started = Instant::now();
    let limits = MetadataLimits {
        max_read_bytes: 1024 * 1024,
        ..MetadataLimits::default()
    };
    let _ = extract(Cursor::new(bytes), name, &limits).expect("in-memory read");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{name} took {:?}",
        started.elapsed()
    );
}

#[test]
fn every_truncation_of_every_fixture_is_handled() {
    for (name, bytes) in fixtures() {
        for len in 0..bytes.len().min(400) {
            check_no_panic(&bytes[..len], name);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn corrupted_fixtures_never_panic(
        index in 0_usize..16,
        cut in any::<prop::sample::Index>(),
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..12),
    ) {
        let fixtures = fixtures();
        let (name, bytes) = &fixtures[index % fixtures.len()];
        let mut bytes = bytes.clone();
        for (at, value) in edits {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        let len = cut.index(bytes.len() + 1);
        check_no_panic(&bytes[..len], name);
    }

    #[test]
    fn random_bytes_never_panic(
        bytes in prop::collection::vec(any::<u8>(), 0..512),
        prefix in 0_usize..17,
        name in prop::sample::select(vec!["a", "a.mp3", "a.mov", "a.ico", "a.aac", "a.txt"]),
    ) {
        // Random tails after a real magic number reach the format parsers.
        let fixtures = fixtures();
        let mut data = fixtures.get(prefix).map(|(_, bytes)| bytes[..bytes.len().min(16)].to_vec()).unwrap_or_default();
        data.extend(bytes);
        check_no_panic(&data, name);
    }
    #[test]
    fn random_box_trees_never_panic(
        boxes in prop::collection::vec(fuzz_box(), 1..4),
        brand in prop::sample::select(vec![*b"isom", *b"qt  ", *b"M4A "]),
    ) {
        let mut ftyp = brand.to_vec();
        ftyp.extend_from_slice(&0_u32.to_be_bytes());
        let mut data = mp4_box(b"ftyp", &ftyp);
        for item in &boxes {
            data.extend(item.bytes());
        }
        check_no_panic(&data, "a.mp4");
        check_no_panic(&data, "a.m4a");
    }
}

#[test]
fn extraction_from_a_reader_stops_when_cancelled() {
    let bytes = vec![b'a'; 100_000];
    let token = CancelToken::default();
    let found = extract_cancellable(
        Cursor::new(&bytes),
        "a.txt",
        &MetadataLimits::default(),
        &token,
    )
    .expect("not cancelled");
    assert!(found.is_some());
    token.cancel();
    assert!(
        extract_cancellable(
            Cursor::new(&bytes),
            "a.txt",
            &MetadataLimits::default(),
            &token,
        )
        .is_err()
    );
}

#[test]
fn the_orientation_of_a_photo_is_read_from_its_exif() {
    macro_rules! fixture {
        ($name:literal) => {
            (
                $name,
                include_bytes!(concat!(
                    "../../../../lcmd-formats/tests/fixtures/image/",
                    $name
                ))
                .as_slice(),
            )
        };
    }
    for (name, bytes) in [
        fixture!("turned-6.jpg"),
        fixture!("turned-6.tif"),
        fixture!("turned-6.webp"),
        fixture!("turned-6.avif"),
        fixture!("turned-6-irot.avif"),
    ] {
        assert_eq!(exif_orientation(bytes), 6, "{name}");
        for length in 0..bytes.len().min(600) {
            assert!(
                matches!(exif_orientation(&bytes[..length]), 1 | 6),
                "{name}"
            );
        }
    }
    for orientation in 1..=8_u8 {
        let mut jpeg = fixture!("turned-1.jpg").1.to_vec();
        let value = jpeg
            .windows(4)
            .position(|bytes| bytes == [1, 0x12, 0, 3])
            .unwrap()
            + 9;
        jpeg[value] = orientation;
        assert_eq!(exif_orientation(&jpeg), orientation);
    }
    assert_eq!(exif_orientation(b""), 1);
}

proptest! {
    #[test]
    fn damaged_exif_gives_an_orientation(at in 0_usize..390, byte in any::<u8>()) {
        let mut jpeg = include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/image/turned-6.jpg"
        )
        .to_vec();
        let at = at % jpeg.len();
        jpeg[at] = byte;
        prop_assert!((1..=8).contains(&exif_orientation(&jpeg)));
    }
}
