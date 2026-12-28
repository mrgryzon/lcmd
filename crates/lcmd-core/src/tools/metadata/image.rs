//! Images: format, dimensions (via `imagesize`), colour details read from the
//! header, and EXIF (via `kamadak-exif`) for JPEG, TIFF, PNG, WebP and HEIF.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom};

use exif::{In, Tag, Value};

use crate::i18n::gettext;
use crate::image::{heif, is_jpeg_xl};
use crate::n_;

use super::{
    Budget, Metadata, MetadataDateTime, MetadataGroup, MetadataKind, MetadataValue, le_u16, le_u32,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Gif,
    Tiff,
    WebP,
    Bmp,
    Ico,
    Heif,
    JpegXl,
}

fn format_of(header: &[u8]) -> Option<Format> {
    Some(if is_jpeg_xl(header) {
        Format::JpegXl
    } else if header.starts_with(b"\x89PNG") {
        Format::Png
    } else if header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Format::Jpeg
    } else if header.starts_with(b"GIF8") {
        Format::Gif
    } else if header.starts_with(b"II*\0") || header.starts_with(b"MM\0*") {
        Format::Tiff
    } else if header.starts_with(b"RIFF") {
        Format::WebP
    } else if header.starts_with(b"BM") {
        Format::Bmp
    } else if header.get(4..8) == Some(b"ftyp") {
        Format::Heif
    } else if header.starts_with(&[0, 0]) {
        Format::Ico
    } else {
        return None;
    })
}

pub(super) fn extract(source: &mut Budget<'_>, header: &[u8]) -> Option<Metadata> {
    let format = format_of(header)?;
    let mut image = MetadataGroup::new(n_!("Image"));
    let name = match format {
        Format::Png => "PNG",
        Format::Jpeg => "JPEG",
        Format::Gif => "GIF",
        Format::Tiff => "TIFF",
        Format::WebP => "WebP",
        Format::Bmp => "BMP",
        Format::Ico => {
            if header.get(2) == Some(&2) {
                "CUR"
            } else {
                "ICO"
            }
        }
        Format::Heif => heif::name(header),
        Format::JpegXl => "JPEG XL",
    };
    image.push(
        "image.format",
        n_!("Format"),
        MetadataValue::Text(name.to_owned()),
    );

    let size = source
        .seek(SeekFrom::Start(0))
        .ok()
        .and_then(|_| imagesize::reader_size(BufReader::new(&mut *source)).ok());
    if let Some(size) = size
        && size.width > 0
        && size.height > 0
    {
        image.push(
            "image.dimensions",
            n_!("Dimensions"),
            MetadataValue::Dimensions {
                width: size.width as u64,
                height: size.height as u64,
            },
        );
    }

    match format {
        Format::Png => png_details(header, &mut image),
        Format::Gif => gif_details(header, &mut image),
        Format::Bmp => bmp_details(header, &mut image),
        Format::WebP => webp_details(header, &mut image),
        Format::Ico => {
            if let Some(count) = le_u16(header, 4) {
                image.push(
                    "image.count",
                    n_!("Images"),
                    MetadataValue::Integer(count.into()),
                );
            }
        }
        Format::Jpeg => {
            if source.seek(SeekFrom::Start(0)).is_ok() {
                jpeg_details(&mut BufReader::new(&mut *source), &mut image);
            }
        }
        Format::Tiff | Format::Heif | Format::JpegXl => {}
    }

    let mut metadata = Metadata {
        kind: MetadataKind::Image,
        groups: Vec::new(),
    };
    let exif = match format {
        Format::Jpeg | Format::Tiff | Format::Png | Format::WebP | Format::Heif => {
            read_exif(source)
        }
        Format::Gif | Format::Bmp | Format::Ico | Format::JpegXl => None,
    };
    let camera = exif.as_ref().map(|exif| {
        if format == Format::Tiff {
            tiff_details(exif, &mut image);
        }
        camera_group(exif)
    });
    metadata.push_group(image);
    if let Some(camera) = camera {
        metadata.push_group(camera);
    }
    Some(metadata)
}

fn png_details(header: &[u8], image: &mut MetadataGroup) {
    if header.get(12..16) != Some(b"IHDR") {
        return;
    }
    let (Some(&depth), Some(&colour)) = (header.get(24), header.get(25)) else {
        return;
    };
    let colour = match colour {
        0 => n_!("Grayscale"),
        2 => n_!("RGB"),
        3 => n_!("Indexed"),
        4 => n_!("Grayscale with alpha"),
        6 => n_!("RGB with alpha"),
        _ => return,
    };
    image.push(
        "image.colour",
        n_!("Color"),
        MetadataValue::Text(gettext(colour)),
    );
    image.push(
        "image.bit_depth",
        n_!("Bit depth"),
        MetadataValue::Integer(depth.into()),
    );
    if header.get(28) == Some(&1) {
        image.push(
            "image.interlaced",
            n_!("Interlaced"),
            MetadataValue::Text(gettext("Yes")),
        );
    }
}

fn gif_details(header: &[u8], image: &mut MetadataGroup) {
    if let Some(&flags) = header.get(10)
        && flags & 0x80 != 0
    {
        image.push(
            "image.palette",
            n_!("Palette colors"),
            MetadataValue::Integer(1_i64 << ((flags & 7) + 1)),
        );
    }
}

fn bmp_details(header: &[u8], image: &mut MetadataGroup) {
    let bits = match le_u32(header, 14) {
        Some(12) => le_u16(header, 24),
        Some(size) if size >= 40 => le_u16(header, 28),
        _ => None,
    };
    if let Some(bits) = bits
        && bits > 0
    {
        image.push(
            "image.bit_depth",
            n_!("Bits per pixel"),
            MetadataValue::Integer(bits.into()),
        );
    }
}

fn webp_details(header: &[u8], image: &mut MetadataGroup) {
    let yes = || MetadataValue::Text(gettext("Yes"));
    match header.get(12..16) {
        Some(b"VP8 ") => image.push(
            "image.compression",
            n_!("Compression"),
            MetadataValue::Text(gettext("Lossy")),
        ),
        Some(b"VP8L") => image.push(
            "image.compression",
            n_!("Compression"),
            MetadataValue::Text(gettext("Lossless")),
        ),
        Some(b"VP8X") => {
            let flags = header.get(20).copied().unwrap_or(0);
            if flags & 0x02 != 0 {
                image.push("image.animated", n_!("Animated"), yes());
            }
            if flags & 0x10 != 0 {
                image.push("image.alpha", n_!("Transparency"), yes());
            }
        }
        _ => {}
    }
}

/// Walks the JPEG markers to the first start-of-frame segment.
fn jpeg_details(reader: &mut (impl Read + Seek), image: &mut MetadataGroup) {
    const MAX_MARKERS: usize = 1024;
    let mut byte = [0_u8; 1];
    let mut soi = [0_u8; 2];
    if reader.read_exact(&mut soi).is_err() {
        return;
    }
    for _ in 0..MAX_MARKERS {
        // Find the next marker (0xFF, then a non-0xFF byte).
        if reader.read_exact(&mut byte).is_err() || byte[0] != 0xFF {
            return;
        }
        let mut marker = 0xFF;
        for _ in 0..64 {
            if reader.read_exact(&mut byte).is_err() {
                return;
            }
            if byte[0] != 0xFF {
                marker = byte[0];
                break;
            }
        }
        match marker {
            0x01 | 0xD0..=0xD8 => continue,
            0xFF | 0x00 | 0xD9 | 0xDA => return,
            _ => {}
        }
        let mut length = [0_u8; 2];
        if reader.read_exact(&mut length).is_err() {
            return;
        }
        let length = u16::from_be_bytes(length);
        if length < 2 {
            return;
        }
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            let mut sof = [0_u8; 6];
            if reader.read_exact(&mut sof).is_err() {
                return;
            }
            let colour = match sof[5] {
                1 => Some(n_!("Grayscale")),
                3 => Some(n_!("Color")),
                4 => Some(n_!("CMYK")),
                _ => None,
            };
            if let Some(colour) = colour {
                image.push(
                    "image.colour",
                    n_!("Color"),
                    MetadataValue::Text(gettext(colour)),
                );
            }
            image.push(
                "image.bit_depth",
                n_!("Bit depth"),
                MetadataValue::Integer(sof[0].into()),
            );
            let encoding = match marker {
                0xC0 => Some(n_!("Baseline")),
                0xC1 => Some(n_!("Extended sequential")),
                0xC2 => Some(n_!("Progressive")),
                0xC3 => Some(n_!("Lossless")),
                _ => None,
            };
            if let Some(encoding) = encoding {
                image.push(
                    "image.encoding",
                    n_!("Encoding"),
                    MetadataValue::Text(gettext(encoding)),
                );
            }
            return;
        }
        if reader
            .seek(SeekFrom::Current(i64::from(length) - 2))
            .is_err()
        {
            return;
        }
    }
}

/// The Exif block of a JPEG is one of the first segments of the file: no more
/// than this is searched for it.
const JPEG_HEAD: usize = 256 * 1024;

/// The Exif orientation of the picture file in `bytes` (JPEG, TIFF, PNG, WebP
/// or HEIF), 1 to 8. A file without one, or with one that cannot be read, is
/// upright: 1. The bytes are untrusted.
#[must_use]
pub fn exif_orientation(bytes: &[u8]) -> u8 {
    let bytes = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        &bytes[..bytes.len().min(JPEG_HEAD)]
    } else {
        bytes
    };
    // Should the parser panic on damaged data, the picture is not turned.
    std::panic::catch_unwind(|| {
        let exif = parse_exif(&mut Cursor::new(bytes))?;
        uint(&exif, Tag::Orientation)
    })
    .ok()
    .flatten()
    .and_then(|value| u8::try_from(value).ok())
    .filter(|value| (1..=8).contains(value))
    .unwrap_or(1)
}

fn read_exif(source: &mut Budget<'_>) -> Option<exif::Exif> {
    source.seek(SeekFrom::Start(0)).ok()?;
    parse_exif(&mut BufReader::new(&mut *source))
}

fn parse_exif(reader: &mut (impl BufRead + Seek)) -> Option<exif::Exif> {
    let mut exif_reader = exif::Reader::new();
    exif_reader.continue_on_error(true);
    match exif_reader.read_from_container(reader) {
        Ok(exif) => Some(exif),
        Err(exif::Error::PartialResult(partial)) => Some(partial.into_inner().0),
        Err(_) => None,
    }
}

fn ascii(exif: &exif::Exif, tag: Tag) -> Option<String> {
    match &exif.get_field(tag, In::PRIMARY)?.value {
        Value::Ascii(parts) => parts
            .iter()
            .map(|part| super::clean_text(&String::from_utf8_lossy(part)))
            .find(|text| !text.is_empty()),
        _ => None,
    }
}

fn uint(exif: &exif::Exif, tag: Tag) -> Option<u32> {
    exif.get_field(tag, In::PRIMARY)?.value.get_uint(0)
}

fn rationals(exif: &exif::Exif, tag: Tag) -> Option<&[exif::Rational]> {
    match &exif.get_field(tag, In::PRIMARY)?.value {
        Value::Rational(values) if !values.is_empty() => Some(values),
        _ => None,
    }
}

fn ratio(value: exif::Rational) -> Option<f64> {
    (value.denom != 0).then(|| f64::from(value.num) / f64::from(value.denom))
}

fn tiff_details(exif: &exif::Exif, image: &mut MetadataGroup) {
    if let Some(bits) = uint(exif, Tag::BitsPerSample)
        && bits > 0
    {
        image.push(
            "image.bit_depth",
            n_!("Bit depth"),
            MetadataValue::Integer(bits.into()),
        );
    }
}

fn datetime(exif: &exif::Exif, tag: Tag, offset_tag: Tag) -> Option<MetadataDateTime> {
    let Value::Ascii(parts) = &exif.get_field(tag, In::PRIMARY)?.value else {
        return None;
    };
    let mut parsed = exif::DateTime::from_ascii(parts.first()?).ok()?;
    if let Some(field) = exif.get_field(offset_tag, In::PRIMARY)
        && let Value::Ascii(offset) = &field.value
        && let Some(offset) = offset.first()
    {
        let _ = parsed.parse_offset(offset);
    }
    if parsed.month == 0 || parsed.month > 12 || parsed.day == 0 || parsed.day > 31 {
        return None;
    }
    if parsed.hour > 23 || parsed.minute > 59 || parsed.second > 60 {
        return None;
    }
    Some(MetadataDateTime {
        year: parsed.year,
        month: parsed.month,
        day: parsed.day,
        hour: parsed.hour,
        minute: parsed.minute,
        second: parsed.second,
        offset: parsed
            .offset
            .filter(|minutes| minutes.unsigned_abs() <= 18 * 60),
    })
}

/// The orientation as a message id; translate it with `gettext`.
fn orientation(value: u32) -> Option<&'static str> {
    Some(match value {
        1 => n_!("Normal"),
        2 => n_!("Mirrored horizontally"),
        3 => n_!("Rotated 180°"),
        4 => n_!("Mirrored vertically"),
        5 => n_!("Mirrored horizontally, rotated 90° counter-clockwise"),
        6 => n_!("Rotated 90° clockwise"),
        7 => n_!("Mirrored horizontally, rotated 90° clockwise"),
        8 => n_!("Rotated 90° counter-clockwise"),
        _ => return None,
    })
}

fn gps_coordinate(exif: &exif::Exif, tag: Tag, ref_tag: Tag) -> Option<(f64, String)> {
    let parts = rationals(exif, tag)?;
    let mut value = 0.0;
    for (part, scale) in parts.iter().zip([1.0, 60.0, 3600.0]) {
        value += ratio(*part)? / scale;
    }
    let reference = ascii(exif, ref_tag).unwrap_or_default();
    Some((value, reference))
}

fn gps_text(exif: &exif::Exif) -> Option<String> {
    let (lat, lat_ref) = gps_coordinate(exif, Tag::GPSLatitude, Tag::GPSLatitudeRef)?;
    let (lon, lon_ref) = gps_coordinate(exif, Tag::GPSLongitude, Tag::GPSLongitudeRef)?;
    if lat > 90.0 || lon > 180.0 {
        return None;
    }
    let lat_ref = if lat_ref.eq_ignore_ascii_case("S") {
        "S"
    } else {
        "N"
    };
    let lon_ref = if lon_ref.eq_ignore_ascii_case("W") {
        "W"
    } else {
        "E"
    };
    let mut text = format!("{lat:.6}° {lat_ref}, {lon:.6}° {lon_ref}");
    if let Some(altitude) = rationals(exif, Tag::GPSAltitude).and_then(|parts| ratio(parts[0])) {
        let below = uint(exif, Tag::GPSAltitudeRef) == Some(1);
        let sign = if below { "-" } else { "" };
        let _ = write!(text, ", {sign}{} m", super::trim_float(altitude, 1));
    }
    Some(text)
}

fn camera_group(exif: &exif::Exif) -> MetadataGroup {
    let mut camera = MetadataGroup::new(n_!("Camera"));
    if let Some(make) = ascii(exif, Tag::Make) {
        camera.push_text("camera.make", n_!("Camera maker"), &make);
    }
    if let Some(model) = ascii(exif, Tag::Model) {
        camera.push_text("camera.model", n_!("Camera model"), &model);
    }
    if let Some(lens) = ascii(exif, Tag::LensModel).or_else(|| ascii(exif, Tag::LensMake)) {
        camera.push_text("camera.lens", n_!("Lens"), &lens);
    }
    let taken = datetime(exif, Tag::DateTimeOriginal, Tag::OffsetTimeOriginal)
        .or_else(|| datetime(exif, Tag::DateTime, Tag::OffsetTime));
    if let Some(taken) = taken {
        camera.push(
            "camera.date_taken",
            n_!("Date taken"),
            MetadataValue::DateTime(taken),
        );
    }
    if let Some(exposure) = rationals(exif, Tag::ExposureTime).map(|parts| parts[0])
        && exposure.denom != 0
    {
        camera.push(
            "camera.exposure_time",
            n_!("Exposure time"),
            MetadataValue::ExposureTime {
                num: exposure.num,
                den: exposure.denom,
            },
        );
    }
    if let Some(f_number) = rationals(exif, Tag::FNumber).and_then(|parts| ratio(parts[0]))
        && f_number > 0.0
    {
        camera.push(
            "camera.f_number",
            n_!("Aperture"),
            MetadataValue::FNumber(f_number),
        );
    }
    if let Some(iso) = uint(exif, Tag::PhotographicSensitivity)
        && iso > 0
    {
        camera.push(
            "camera.iso",
            n_!("ISO speed"),
            MetadataValue::Integer(iso.into()),
        );
    }
    if let Some(focal) = rationals(exif, Tag::FocalLength).and_then(|parts| ratio(parts[0]))
        && focal > 0.0
    {
        camera.push(
            "camera.focal_length",
            n_!("Focal length"),
            MetadataValue::FocalLength(focal),
        );
    }
    if let Some(focal) = uint(exif, Tag::FocalLengthIn35mmFilm)
        && focal > 0
    {
        camera.push(
            "camera.focal_length_35mm",
            n_!("Focal length (35 mm equivalent)"),
            MetadataValue::FocalLength(f64::from(focal)),
        );
    }
    if let Some(flash) = uint(exif, Tag::Flash) {
        let text = if flash & 0x20 != 0 {
            n_!("No flash")
        } else if flash & 1 != 0 {
            n_!("Fired")
        } else {
            n_!("Did not fire")
        };
        camera.push(
            "camera.flash",
            n_!("Flash"),
            MetadataValue::Text(gettext(text)),
        );
    }
    if let Some(text) = uint(exif, Tag::Orientation).and_then(orientation) {
        camera.push(
            "camera.orientation",
            n_!("Orientation"),
            MetadataValue::Text(gettext(text)),
        );
    }
    if let Some(gps) = gps_text(exif) {
        camera.push("camera.gps", n_!("GPS position"), MetadataValue::Text(gps));
    }
    if let Some(software) = ascii(exif, Tag::Software) {
        camera.push_text("camera.software", n_!("Software"), &software);
    }
    camera
}
