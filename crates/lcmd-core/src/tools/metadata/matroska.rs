//! Matroska / `WebM` (EBML): the Segment's Info (duration, timecode scale,
//! title, muxing and writing application) and Tracks (type, codec, video
//! size, display size, frame rate from the default duration, bit depth,
//! audio channels, sample rate, language, name).
//!
//! Bounds: at most [`MetadataLimits::max_boxes`] elements, nesting depth 8,
//! element IDs of 1–4 bytes and sizes of 1–8 bytes (a first byte of zero is
//! invalid and ends the walk; an all-ones size is "unknown"), sizes clamped
//! to the parent. Only the master elements we describe are entered; every
//! other element is skipped by seeking, without reading it (`SeekHead`,
//! Cues, Attachments, Chapters, Tags), and the walk stops at the first
//! Cluster. An element of unknown size extends to its parent's end and ends
//! at the first element of its own or a higher level; an unknown size on an
//! element we would have to skip ends the walk. Every payload is read
//! through [`read_capped`] with a small cap; at most
//! [`super::media::MAX_TRACKS`] tracks are recorded.

use std::io::{self, Seek, SeekFrom};
use std::time::Duration;

use super::media::{
    MAX_TRACKS, MediaInfo, MediaTrack, TrackKind, video_fourcc_name, wave_format_name,
};
use super::{Budget, Metadata, MetadataLimits, bytes_at, le_u16, read_capped, read_up_to};

const MAX_DEPTH: usize = 8;
/// Bytes of a string element that are read (titles, names, codec IDs).
const MAX_TEXT: u64 = 2048;
/// Bytes of `CodecPrivate` read (for the `BITMAPINFOHEADER` / `WAVEFORMATEX`
/// of `V_MS/VFW/FOURCC` and `A_MS/ACM`).
const MAX_PRIVATE: u64 = 64;

mod id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const DOC_TYPE: u32 = 0x4282;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const SEEK_HEAD: u32 = 0x114D_9B74;
    pub const INFO: u32 = 0x1549_A966;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const CUES: u32 = 0x1C53_BB6B;
    pub const ATTACHMENTS: u32 = 0x1941_A469;
    pub const CHAPTERS: u32 = 0x1043_A770;
    pub const TAGS: u32 = 0x1254_C367;
    pub const TIMECODE_SCALE: u32 = 0x2A_D7B1;
    pub const DURATION: u32 = 0x4489;
    pub const TITLE: u32 = 0x7BA9;
    pub const MUXING_APP: u32 = 0x4D80;
    pub const WRITING_APP: u32 = 0x5741;
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const TRACK_TYPE: u32 = 0x83;
    pub const CODEC_ID: u32 = 0x86;
    pub const CODEC_PRIVATE: u32 = 0x63A2;
    pub const NAME: u32 = 0x536E;
    pub const LANGUAGE: u32 = 0x22_B59C;
    pub const LANGUAGE_BCP47: u32 = 0x22_B59D;
    pub const DEFAULT_DURATION: u32 = 0x23_E383;
    pub const VIDEO: u32 = 0xE0;
    pub const AUDIO: u32 = 0xE1;
    pub const PIXEL_WIDTH: u32 = 0xB0;
    pub const PIXEL_HEIGHT: u32 = 0xBA;
    pub const DISPLAY_WIDTH: u32 = 0x54B0;
    pub const DISPLAY_HEIGHT: u32 = 0x54BA;
    pub const COLOUR: u32 = 0x55B0;
    pub const BITS_PER_CHANNEL: u32 = 0x55B2;
    pub const SAMPLING_FREQUENCY: u32 = 0xB5;
    pub const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
    pub const CHANNELS: u32 = 0x9F;
    pub const BIT_DEPTH: u32 = 0x6264;
}

/// EBML magic plus a Matroska or `WebM` doc type in the first bytes.
pub(super) fn detect(header: &[u8]) -> bool {
    header.starts_with(&id::EBML.to_be_bytes())
        && (contains(header, b"matroska") || contains(header, b"webm"))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The master elements we enter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Master {
    Top,
    Ebml,
    Segment,
    Info,
    Tracks,
    TrackEntry,
    Video,
    Audio,
    Colour,
}

impl Master {
    /// The EBML level of the master's children.
    fn child_level(self) -> u8 {
        match self {
            Self::Top => 0,
            Self::Ebml | Self::Segment => 1,
            Self::Info | Self::Tracks => 2,
            Self::TrackEntry => 3,
            Self::Video | Self::Audio => 4,
            Self::Colour => 5,
        }
    }

    fn child(self, element: u32) -> Option<Self> {
        Some(match (self, element) {
            (Self::Top, id::EBML) => Self::Ebml,
            (Self::Top, id::SEGMENT) => Self::Segment,
            (Self::Segment, id::INFO) => Self::Info,
            (Self::Segment, id::TRACKS) => Self::Tracks,
            (Self::Tracks, id::TRACK_ENTRY) => Self::TrackEntry,
            (Self::TrackEntry, id::VIDEO) => Self::Video,
            (Self::TrackEntry, id::AUDIO) => Self::Audio,
            (Self::Video, id::COLOUR) => Self::Colour,
            _ => return None,
        })
    }
}

/// The level of a known master ID (`None` for leaves and unknown IDs).
fn level_of(element: u32) -> Option<u8> {
    match element {
        id::EBML | id::SEGMENT => Some(0),
        id::SEEK_HEAD
        | id::INFO
        | id::TRACKS
        | id::CLUSTER
        | id::CUES
        | id::ATTACHMENTS
        | id::CHAPTERS
        | id::TAGS => Some(1),
        id::TRACK_ENTRY => Some(2),
        id::VIDEO | id::AUDIO => Some(3),
        id::COLOUR => Some(4),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Header {
    id: u32,
    /// `None` for the reserved "unknown size".
    size: Option<u64>,
    /// Bytes of ID and size.
    len: u64,
}

/// The length of a variable-size integer from its first byte (1–8; `None`
/// for a zero byte).
fn vint_len(first: u8) -> Option<usize> {
    (first != 0).then(|| first.leading_zeros() as usize + 1)
}

/// An element header: an ID of 1–4 bytes (marker kept) and a size of 1–8
/// bytes (marker removed; all ones means unknown).
fn parse_header(buf: &[u8]) -> Option<Header> {
    let id_len = vint_len(*buf.first()?)?;
    if id_len > 4 {
        return None;
    }
    let id = buf
        .get(..id_len)?
        .iter()
        .fold(0_u32, |acc, &byte| (acc << 8) | u32::from(byte));
    let size_first = *buf.get(id_len)?;
    let size_len = vint_len(size_first)?;
    let rest = buf.get(id_len + 1..id_len + size_len)?;
    // size_len is 1..=8, so the mask and the shifts stay in range.
    let mut size = u64::from(size_first) & (0xFF_u64 >> size_len);
    for &byte in rest {
        size = (size << 8) | u64::from(byte);
    }
    let unknown = (1_u64 << (7 * size_len)) - 1;
    Some(Header {
        id,
        size: (size != unknown).then_some(size),
        len: (id_len + size_len) as u64,
    })
}

#[derive(Default)]
struct Entry {
    kind: u64,
    codec_id: String,
    private: Vec<u8>,
    name: Option<String>,
    language: Option<String>,
    language_bcp47: Option<String>,
    default_duration: u64,
    pixel_width: u64,
    pixel_height: u64,
    display_width: u64,
    display_height: u64,
    bits_per_channel: u64,
    sampling: f64,
    output_sampling: f64,
    channels: u64,
    bit_depth: u64,
}

#[derive(Default)]
struct Parser {
    elements_left: usize,
    doc_type: String,
    timecode_scale: u64,
    duration: Option<f64>,
    title: Option<String>,
    muxing_app: Option<String>,
    writing_app: Option<String>,
    tracks: Vec<Entry>,
    /// Whether the current `TrackEntry` is recorded (false past the limit).
    in_track: bool,
}

pub(super) fn extract(source: &mut Budget<'_>, limits: &MetadataLimits) -> Option<Metadata> {
    let end = source.seek(SeekFrom::End(0)).ok()?;
    let mut parser = Parser {
        elements_left: limits.max_boxes,
        ..Parser::default()
    };
    // A truncated or malformed file still reports what was found.
    let _ = parser.walk(source, 0, end, 0, Master::Top, false);
    let mut info = parser.into_info();
    info.file_size = Some(end);
    Some(info.into_metadata())
}

impl Parser {
    /// Walks the children of `master` in `start..end`. Returns where the
    /// walk ended (for an element of unknown size: at the first element that
    /// is not its child), or `None` when the whole parse stops.
    fn walk(
        &mut self,
        src: &mut Budget<'_>,
        start: u64,
        end: u64,
        depth: usize,
        master: Master,
        unknown_size: bool,
    ) -> io::Result<Option<u64>> {
        let mut pos = start;
        while pos < end {
            if self.elements_left == 0 {
                return Ok(None);
            }
            self.elements_left -= 1;
            src.seek(SeekFrom::Start(pos))?;
            let mut buf = [0_u8; 12];
            let want = usize::try_from((end - pos).min(12)).unwrap_or(12);
            let got = read_up_to(src, &mut buf[..want])?;
            let Some(head) = buf.get(..got).and_then(parse_header) else {
                return Ok(None);
            };
            if unknown_size && level_of(head.id).is_some_and(|level| level < master.child_level()) {
                return Ok(Some(pos));
            }
            let Some(body) = pos.checked_add(head.len).filter(|body| *body <= end) else {
                return Ok(None);
            };
            let element_end = head
                .size
                .map_or(end, |size| body.saturating_add(size).min(end));
            if master == Master::Segment && head.id == id::CLUSTER {
                return Ok(None);
            }
            if let Some(child) = master.child(head.id) {
                if depth >= MAX_DEPTH {
                    return Ok(None);
                }
                if child == Master::TrackEntry {
                    self.in_track = self.tracks.len() < MAX_TRACKS;
                    if self.in_track {
                        self.tracks.push(Entry::default());
                    }
                }
                let unknown = head.size.is_none();
                let Some(stop) = self.walk(src, body, element_end, depth + 1, child, unknown)?
                else {
                    return Ok(None);
                };
                if child == Master::Segment {
                    return Ok(None);
                }
                pos = if unknown { stop } else { element_end };
                continue;
            }
            if head.size.is_none() {
                // Neither entered nor skippable.
                return Ok(None);
            }
            src.seek(SeekFrom::Start(body))?;
            self.leaf(src, master, head.id, element_end - body)?;
            pos = element_end;
        }
        Ok(Some(pos))
    }

    /// A leaf element; the source is positioned at its body.
    fn leaf(
        &mut self,
        src: &mut Budget<'_>,
        master: Master,
        element: u32,
        size: u64,
    ) -> io::Result<()> {
        let track = if self.in_track {
            self.tracks.last_mut()
        } else {
            None
        };
        match (master, element) {
            (Master::Ebml, id::DOC_TYPE) => self.doc_type = read_text(src, size)?,
            (Master::Info, id::TIMECODE_SCALE) => {
                self.timecode_scale = read_uint(src, size)?.unwrap_or(0);
            }
            (Master::Info, id::DURATION) => self.duration = read_float(src, size)?,
            (Master::Info, id::TITLE) => self.title = Some(read_text(src, size)?),
            (Master::Info, id::MUXING_APP) => self.muxing_app = Some(read_text(src, size)?),
            (Master::Info, id::WRITING_APP) => self.writing_app = Some(read_text(src, size)?),
            (Master::TrackEntry | Master::Video | Master::Audio | Master::Colour, _) => {
                if let Some(track) = track {
                    track_leaf(src, track, master, element, size)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn into_info(self) -> MediaInfo {
        let mut info = MediaInfo::new(if self.doc_type.trim_end_matches('\0') == "webm" {
            "WebM"
        } else {
            "Matroska"
        });
        let scale = if self.timecode_scale == 0 {
            1_000_000
        } else {
            self.timecode_scale
        };
        info.duration = self
            .duration
            .map(|units| units * scale as f64 / 1e9)
            .filter(|secs| secs.is_finite() && *secs > 0.0 && *secs < 1e10)
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
        info.title = self.title;
        info.encoder = self.writing_app;
        info.muxer = self.muxing_app;
        for entry in self.tracks {
            if let Some(track) = media_track(entry) {
                info.add_track(track);
            }
        }
        info
    }
}

fn track_leaf(
    src: &mut Budget<'_>,
    track: &mut Entry,
    master: Master,
    element: u32,
    size: u64,
) -> io::Result<()> {
    let uint = |src: &mut Budget<'_>| read_uint(src, size).map(|value| value.unwrap_or(0));
    match (master, element) {
        (Master::TrackEntry, id::TRACK_TYPE) => track.kind = uint(src)?,
        (Master::TrackEntry, id::CODEC_ID) => track.codec_id = read_text(src, size)?,
        (Master::TrackEntry, id::CODEC_PRIVATE) => {
            track.private = read_capped(src, size.min(MAX_PRIVATE))?;
        }
        (Master::TrackEntry, id::NAME) => track.name = Some(read_text(src, size)?),
        (Master::TrackEntry, id::LANGUAGE) => track.language = Some(read_text(src, size)?),
        (Master::TrackEntry, id::LANGUAGE_BCP47) => {
            track.language_bcp47 = Some(read_text(src, size)?);
        }
        (Master::TrackEntry, id::DEFAULT_DURATION) => track.default_duration = uint(src)?,
        (Master::Video, id::PIXEL_WIDTH) => track.pixel_width = uint(src)?,
        (Master::Video, id::PIXEL_HEIGHT) => track.pixel_height = uint(src)?,
        (Master::Video, id::DISPLAY_WIDTH) => track.display_width = uint(src)?,
        (Master::Video, id::DISPLAY_HEIGHT) => track.display_height = uint(src)?,
        (Master::Colour, id::BITS_PER_CHANNEL) => track.bits_per_channel = uint(src)?,
        (Master::Audio, id::SAMPLING_FREQUENCY) => {
            track.sampling = read_float(src, size)?.unwrap_or(0.0);
        }
        (Master::Audio, id::OUTPUT_SAMPLING_FREQUENCY) => {
            track.output_sampling = read_float(src, size)?.unwrap_or(0.0);
        }
        (Master::Audio, id::CHANNELS) => track.channels = uint(src)?,
        (Master::Audio, id::BIT_DEPTH) => track.bit_depth = uint(src)?,
        _ => {}
    }
    Ok(())
}

fn media_track(entry: Entry) -> Option<MediaTrack> {
    let kind = match entry.kind {
        1 => TrackKind::Video,
        2 => TrackKind::Audio,
        0x11 => TrackKind::Subtitle,
        _ => return None,
    };
    let small = |value: u64| u32::try_from(value).unwrap_or(0);
    let mut track = MediaTrack::new(kind);
    track.codec = codec_name(entry.codec_id.trim_end_matches('\0'), &entry.private);
    track.name = entry.name;
    track.language = entry.language_bcp47.or(entry.language);
    match kind {
        TrackKind::Video => {
            track.width = entry.pixel_width;
            track.height = entry.pixel_height;
            track.display_width = entry.display_width;
            track.display_height = entry.display_height;
            track.bit_depth = small(entry.bits_per_channel);
            track.frame_rate =
                (entry.default_duration > 0).then_some(1e9 / entry.default_duration as f64);
        }
        TrackKind::Audio => {
            let rate = if entry.output_sampling > 0.0 {
                entry.output_sampling
            } else {
                entry.sampling
            };
            if rate.is_finite() && (1.0..1e7).contains(&rate) {
                // In range of u32 by the check above.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let rate = rate.round() as u32;
                track.sample_rate = rate;
            }
            track.channels = small(entry.channels);
            track.bit_depth = small(entry.bit_depth);
        }
        TrackKind::Subtitle => {}
    }
    Some(track)
}

/// The friendly name of a Matroska codec ID; unknown IDs as they are.
fn codec_name(codec: &str, private: &[u8]) -> Option<String> {
    let name = match codec {
        "" => return None,
        "V_MPEG4/ISO/AVC" => "H.264 (AVC)",
        "V_MPEGH/ISO/HEVC" => "H.265 (HEVC)",
        "V_MPEGI/ISO/VVC" => "H.266 (VVC)",
        "V_AV1" => "AV1",
        "V_VP8" => "VP8",
        "V_VP9" => "VP9",
        "V_THEORA" => "Theora",
        "V_MPEG1" => "MPEG-1 Video",
        "V_MPEG2" => "MPEG-2 Video",
        "V_MPEG4/ISO/SP" | "V_MPEG4/ISO/ASP" | "V_MPEG4/ISO/AP" => "MPEG-4 Visual",
        "V_MPEG4/MS/V3" => "Microsoft MPEG-4 v3",
        "V_PRORES" => "Apple ProRes",
        "V_FFV1" => "FFV1",
        "V_MJPEG" => "Motion JPEG",
        "V_UNCOMPRESSED" => "Uncompressed",
        "V_DIRAC" => "Dirac",
        "V_MS/VFW/FOURCC" => {
            return bytes_at::<4>(private, 16).and_then(video_fourcc_name);
        }
        "A_AC3" | "A_AC3/BSID9" | "A_AC3/BSID10" => "AC-3",
        "A_EAC3" => "E-AC-3",
        "A_TRUEHD" => "TrueHD",
        "A_MLP" => "MLP",
        "A_OPUS" => "Opus",
        "A_VORBIS" => "Vorbis",
        "A_FLAC" => "FLAC",
        "A_ALAC" => "Apple Lossless",
        "A_MPEG/L3" => "MP3",
        "A_MPEG/L2" => "MP2",
        "A_MPEG/L1" => "MP1",
        "A_TTA1" => "TTA",
        "A_WAVPACK4" => "WavPack",
        "A_MS/ACM" => {
            let tag = match le_u16(private, 0) {
                Some(0xFFFE) => le_u16(private, 24),
                tag => tag,
            };
            return tag.map(wave_format_name);
        }
        "S_TEXT/UTF8" | "S_TEXT/ASCII" => "SubRip",
        "S_TEXT/SSA" | "S_SSA" => "SSA",
        "S_TEXT/ASS" | "S_ASS" => "ASS",
        "S_TEXT/WEBVTT" => "WebVTT",
        "S_TEXT/USF" => "USF",
        "S_VOBSUB" => "VobSub",
        "S_HDMV/PGS" => "PGS",
        "S_HDMV/TEXTST" => "HDMV text",
        "S_DVBSUB" => "DVB subtitles",
        "S_KATE" => "Kate",
        _ if codec.starts_with("A_AAC") => "AAC",
        _ if codec.starts_with("A_DTS") => "DTS",
        _ if codec.starts_with("A_PCM/") => "PCM",
        _ if codec.starts_with("A_REAL/") => "RealAudio",
        _ if codec.starts_with("V_REAL/") => "RealVideo",
        _ if codec.starts_with("D_WEBVTT/") => "WebVTT",
        _ => return Some(codec.to_owned()),
    };
    Some(name.to_owned())
}

/// An unsigned integer of 0–8 bytes; `None` for other sizes or a short read.
fn read_uint(src: &mut Budget<'_>, size: u64) -> io::Result<Option<u64>> {
    if size > 8 {
        return Ok(None);
    }
    let data = read_capped(src, size)?;
    if data.len() as u64 != size {
        return Ok(None);
    }
    Ok(Some(
        data.iter()
            .fold(0_u64, |acc, &byte| (acc << 8) | u64::from(byte)),
    ))
}

/// A float of 0, 4 or 8 bytes.
fn read_float(src: &mut Budget<'_>, size: u64) -> io::Result<Option<f64>> {
    if !matches!(size, 0 | 4 | 8) {
        return Ok(None);
    }
    let data = read_capped(src, size)?;
    Ok(match data.len() {
        0 if size == 0 => Some(0.0),
        4 => bytes_at::<4>(&data, 0).map(|bytes| f64::from(f32::from_be_bytes(bytes))),
        8 => bytes_at::<8>(&data, 0).map(f64::from_be_bytes),
        _ => None,
    })
}

/// A string element, at most [`MAX_TEXT`] bytes, up to its first NUL.
fn read_text(src: &mut Budget<'_>, size: u64) -> io::Result<String> {
    let data = read_capped(src, size.min(MAX_TEXT))?;
    let data = data.split(|&byte| byte == 0).next().unwrap_or_default();
    Ok(String::from_utf8_lossy(data).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_validate_vint_lengths() {
        assert_eq!(
            parse_header(&[0x1A, 0x45, 0xDF, 0xA3, 0x84]),
            Some(Header {
                id: id::EBML,
                size: Some(4),
                len: 5
            })
        );
        // All-ones sizes of every length are unknown.
        assert_eq!(parse_header(&[0xEC, 0xFF]).unwrap().size, None);
        let mut eight = vec![0xEC, 0x01];
        eight.extend_from_slice(&[0xFF; 7]);
        assert_eq!(parse_header(&eight).unwrap().size, None);
        // The largest known 8-byte size.
        eight[8] = 0xFE;
        assert_eq!(parse_header(&eight).unwrap().size, Some((1 << 56) - 2));
        // Zero first bytes, IDs longer than 4 bytes and short input fail.
        assert_eq!(parse_header(&[0x00, 0x81]), None);
        assert_eq!(parse_header(&[0xEC, 0x00]), None);
        assert_eq!(parse_header(&[0x08, 1, 2, 3, 4, 0x81]), None);
        assert_eq!(parse_header(&[0xEC, 0x40]), None);
        assert_eq!(parse_header(&[]), None);
    }

    #[test]
    fn codec_names() {
        assert_eq!(codec_name("V_VP9", &[]).as_deref(), Some("VP9"));
        assert_eq!(
            codec_name("V_MPEG4/ISO/AVC", &[]).as_deref(),
            Some("H.264 (AVC)")
        );
        assert_eq!(codec_name("A_OPUS", &[]).as_deref(), Some("Opus"));
        assert_eq!(
            codec_name("A_AAC/MPEG4/LC/SBR", &[]).as_deref(),
            Some("AAC")
        );
        assert_eq!(codec_name("A_DTS/EXPRESS", &[]).as_deref(), Some("DTS"));
        assert_eq!(codec_name("S_TEXT/UTF8", &[]).as_deref(), Some("SubRip"));
        assert_eq!(codec_name("X_NEW", &[]).as_deref(), Some("X_NEW"));
        assert_eq!(codec_name("", &[]), None);
        let mut bitmap = vec![0; 16];
        bitmap.extend_from_slice(b"XVID");
        assert_eq!(
            codec_name("V_MS/VFW/FOURCC", &bitmap).as_deref(),
            Some("MPEG-4 Visual")
        );
        assert_eq!(codec_name("V_MS/VFW/FOURCC", &[1, 2]), None);
        assert_eq!(
            codec_name("A_MS/ACM", &0x55_u16.to_le_bytes()).as_deref(),
            Some("MP3")
        );
    }
}
