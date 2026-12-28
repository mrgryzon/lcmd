//! The shared model of a media container (MP4, Matroska/WebM, AVI, MPEG-TS,
//! Ogg Theora) and its rendering, so every format shows the same groups and
//! labels:
//!
//! - "General": format, duration, overall bit rate (file size / duration),
//!   title, encoder and muxer;
//! - one group per video track ("Video", or "Video 1", "Video 2" …):
//!   codec, resolution, display aspect (only when it differs from the
//!   resolution), frame rate, bit depth, language, name;
//! - one group per audio track ("Audio" or "Audio 1" …): codec, channels,
//!   sample rate, bit depth, language, name;
//! - "Subtitles": one line listing the subtitle tracks' languages and formats.
//!
//! A file without video tracks but with audio is reported as
//! [`MetadataKind::Audio`] (for example a Matroska `.mka`).
//!
//! Also the codec-name tables shared by several containers: `FourCC`s
//! (AVI, Matroska `V_MS/VFW/FOURCC`) and WAVE format tags (AVI, Matroska
//! `A_MS/ACM`).

use std::time::Duration;

use crate::i18n::{Fill, gettext};
use crate::n_;

use super::{Metadata, MetadataGroup, MetadataKind, MetadataValue, clean_text, trim_float};

/// The most tracks a parser records; further tracks are ignored.
pub(super) const MAX_TRACKS: usize = 64;

const VIDEO_TITLES: [&str; 8] = [
    n_!("Video 1"),
    n_!("Video 2"),
    n_!("Video 3"),
    n_!("Video 4"),
    n_!("Video 5"),
    n_!("Video 6"),
    n_!("Video 7"),
    n_!("Video 8"),
];
const AUDIO_TITLES: [&str; 16] = [
    n_!("Audio 1"),
    n_!("Audio 2"),
    n_!("Audio 3"),
    n_!("Audio 4"),
    n_!("Audio 5"),
    n_!("Audio 6"),
    n_!("Audio 7"),
    n_!("Audio 8"),
    n_!("Audio 9"),
    n_!("Audio 10"),
    n_!("Audio 11"),
    n_!("Audio 12"),
    n_!("Audio 13"),
    n_!("Audio 14"),
    n_!("Audio 15"),
    n_!("Audio 16"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

/// One track as a container describes it; zero / `None` means unknown.
#[derive(Clone, Debug, Default)]
pub(super) struct MediaTrack {
    pub kind: Option<TrackKind>,
    pub codec: Option<String>,
    pub width: u64,
    pub height: u64,
    /// The display size or aspect ratio (any unit: only the ratio is used).
    pub display_width: u64,
    pub display_height: u64,
    pub frame_rate: Option<f64>,
    pub bit_depth: u32,
    pub channels: u32,
    pub sample_rate: u32,
    pub language: Option<String>,
    pub name: Option<String>,
}

impl MediaTrack {
    pub fn new(kind: TrackKind) -> Self {
        Self {
            kind: Some(kind),
            ..Self::default()
        }
    }
}

/// What a container parser found.
#[derive(Clone, Debug, Default)]
pub(super) struct MediaInfo {
    pub format: String,
    pub duration: Option<Duration>,
    pub file_size: Option<u64>,
    pub title: Option<String>,
    pub encoder: Option<String>,
    pub muxer: Option<String>,
    pub tracks: Vec<MediaTrack>,
}

impl MediaInfo {
    pub fn new(format: &str) -> Self {
        Self {
            format: format.to_owned(),
            ..Self::default()
        }
    }

    /// Adds a track unless [`MAX_TRACKS`] are recorded; returns it.
    pub fn add_track(&mut self, track: MediaTrack) -> Option<&mut MediaTrack> {
        if self.tracks.len() >= MAX_TRACKS {
            return None;
        }
        self.tracks.push(track);
        self.tracks.last_mut()
    }

    fn count(&self, kind: TrackKind) -> usize {
        self.tracks
            .iter()
            .filter(|track| track.kind == Some(kind))
            .count()
    }

    pub fn into_metadata(self) -> Metadata {
        let video_count = self.count(TrackKind::Video);
        let audio_count = self.count(TrackKind::Audio);
        let kind = if video_count == 0 && audio_count > 0 {
            MetadataKind::Audio
        } else {
            MetadataKind::Video
        };
        let mut metadata = Metadata {
            kind,
            groups: Vec::new(),
        };
        metadata.push_group(self.general_group());
        let (mut video_index, mut audio_index) = (0, 0);
        let mut subtitles = Vec::new();
        for track in &self.tracks {
            match track.kind {
                Some(TrackKind::Video) => {
                    let title = numbered(n_!("Video"), &VIDEO_TITLES, video_index, video_count);
                    video_index += 1;
                    if let Some(title) = title {
                        metadata.push_group(video_group(title, track));
                    }
                }
                Some(TrackKind::Audio) => {
                    let title = numbered(n_!("Audio"), &AUDIO_TITLES, audio_index, audio_count);
                    audio_index += 1;
                    if let Some(title) = title {
                        metadata.push_group(audio_group(title, track));
                    }
                }
                Some(TrackKind::Subtitle) => subtitles.push(subtitle_line(track)),
                None => {}
            }
        }
        if !subtitles.is_empty() {
            let mut group = MetadataGroup::new(n_!("Subtitles"));
            group.push_text("subtitles.tracks", n_!("Tracks"), &subtitles.join(", "));
            metadata.push_group(group);
        }
        metadata
    }

    fn general_group(&self) -> MetadataGroup {
        let mut group = MetadataGroup::new(n_!("General"));
        group.push_text("general.format", n_!("Format"), &self.format);
        if let Some(duration) = self.duration.filter(|duration| !duration.is_zero()) {
            group.push(
                "general.duration",
                n_!("Duration"),
                MetadataValue::Duration(duration),
            );
            if let Some(bitrate) = self
                .file_size
                .and_then(|size| overall_bitrate(size, duration))
            {
                group.push(
                    "general.bitrate",
                    n_!("Overall bit rate"),
                    MetadataValue::Bitrate(bitrate),
                );
            }
        }
        if let Some(title) = &self.title {
            group.push_text("general.title", n_!("Title"), title);
        }
        if let Some(encoder) = &self.encoder {
            group.push_text("general.encoder", n_!("Encoder"), encoder);
        }
        if let Some(muxer) = self
            .muxer
            .as_ref()
            .filter(|muxer| self.encoder.as_ref() != Some(*muxer))
        {
            group.push_text("general.muxer", n_!("Muxer"), muxer);
        }
        group
    }
}

/// "Video" for a single track, "Video 2" for the second of several; `None`
/// past the title table (such tracks are not shown).
fn numbered(
    single: &'static str,
    titles: &[&'static str],
    index: usize,
    count: usize,
) -> Option<&'static str> {
    if count == 1 {
        Some(single)
    } else {
        titles.get(index).copied()
    }
}

fn overall_bitrate(size: u64, duration: Duration) -> Option<u64> {
    let nanos = duration.as_nanos();
    if nanos < 1_000_000 {
        return None;
    }
    let bits = u128::from(size).checked_mul(8_000_000_000)?;
    u64::try_from(bits / nanos).ok().filter(|bits| *bits > 0)
}

fn video_group(title: &'static str, track: &MediaTrack) -> MetadataGroup {
    let mut group = MetadataGroup::new(title);
    if let Some(codec) = &track.codec {
        group.push_text("video.codec", n_!("Codec"), codec);
    }
    if track.width > 0 && track.height > 0 {
        group.push(
            "video.dimensions",
            n_!("Resolution"),
            MetadataValue::Dimensions {
                width: track.width,
                height: track.height,
            },
        );
    }
    if let Some(aspect) = display_aspect(track) {
        group.push(
            "video.display_aspect",
            n_!("Display aspect"),
            MetadataValue::Text(aspect),
        );
    }
    if let Some(fps) = track
        .frame_rate
        .filter(|fps| fps.is_finite() && *fps > 0.0 && *fps < 10_000.0)
    {
        group.push(
            "video.frame_rate",
            n_!("Frame rate"),
            MetadataValue::FrameRate(fps),
        );
    }
    if (1..=64).contains(&track.bit_depth) {
        group.push(
            "video.bit_depth",
            n_!("Bit depth"),
            MetadataValue::Integer(track.bit_depth.into()),
        );
    }
    push_language_and_name(&mut group, track, "video.language", "video.name");
    group
}

fn audio_group(title: &'static str, track: &MediaTrack) -> MetadataGroup {
    let mut group = MetadataGroup::new(title);
    if let Some(codec) = &track.codec {
        group.push_text("audio.codec", n_!("Codec"), codec);
    }
    if (1..1024).contains(&track.channels) {
        group.push(
            "audio.channels",
            n_!("Channels"),
            MetadataValue::Channels(track.channels),
        );
    }
    if (1..10_000_000).contains(&track.sample_rate) {
        group.push(
            "audio.sample_rate",
            n_!("Sample rate"),
            MetadataValue::SampleRate(track.sample_rate),
        );
    }
    if (1..=64).contains(&track.bit_depth) {
        group.push(
            "audio.bit_depth",
            n_!("Bit depth"),
            MetadataValue::Integer(track.bit_depth.into()),
        );
    }
    push_language_and_name(&mut group, track, "audio.language", "audio.name");
    group
}

fn push_language_and_name(
    group: &mut MetadataGroup,
    track: &MediaTrack,
    language_key: &'static str,
    name_key: &'static str,
) {
    if let Some(language) = track.language.as_deref().and_then(language_name) {
        group.push(language_key, n_!("Language"), MetadataValue::Text(language));
    }
    if let Some(name) = &track.name {
        group.push_text(name_key, n_!("Name"), name);
    }
}

/// "English (`SubRip`)", "Unknown language (PGS)".
fn subtitle_line(track: &MediaTrack) -> String {
    let language = track
        .language
        .as_deref()
        .and_then(language_name)
        .unwrap_or_else(|| gettext("Unknown language"));
    match &track.codec {
        Some(codec) => format!("{language} ({})", clean_text(codec)),
        None => language,
    }
}

/// The display aspect ratio when it differs from the resolution's ratio by
/// more than 1 %: "16:9", "4:3" or "2.39:1".
fn display_aspect(track: &MediaTrack) -> Option<String> {
    let (dw, dh) = (track.display_width, track.display_height);
    if dw == 0 || dh == 0 {
        return None;
    }
    let display = dw as f64 / dh as f64;
    if track.width > 0 && track.height > 0 {
        let coded = track.width as f64 / track.height as f64;
        if (display / coded - 1.0).abs() < 0.01 {
            return None;
        }
    }
    Some(aspect_text(display))
}

pub(super) fn aspect_text(ratio: f64) -> String {
    const COMMON: [(u32, u32); 7] = [(4, 3), (16, 9), (16, 10), (5, 4), (3, 2), (1, 1), (21, 9)];
    for (w, h) in COMMON {
        if (ratio / (f64::from(w) / f64::from(h)) - 1.0).abs() < 0.01 {
            return format!("{w}:{h}");
        }
    }
    format!("{}:1", trim_float(ratio, 2))
}

/// A language code as a name ("eng" / "en" / "en-US" → "English"); unknown
/// codes are shown as they are, "und" and empty codes give `None`.
pub(super) fn language_name(code: &str) -> Option<String> {
    let code = clean_text(code);
    let primary = code
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if primary.is_empty() || matches!(primary.as_str(), "und" | "mis" | "zxx" | "mul") {
        return None;
    }
    let name = match primary.as_str() {
        "en" | "eng" => n_!("English"),
        "de" | "ger" | "deu" => n_!("German"),
        "fr" | "fre" | "fra" => n_!("French"),
        "es" | "spa" => n_!("Spanish"),
        "it" | "ita" => n_!("Italian"),
        "pt" | "por" => n_!("Portuguese"),
        "nl" | "dut" | "nld" => n_!("Dutch"),
        "sv" | "swe" => n_!("Swedish"),
        "da" | "dan" => n_!("Danish"),
        "no" | "nor" | "nb" | "nob" => n_!("Norwegian"),
        "fi" | "fin" => n_!("Finnish"),
        "pl" | "pol" => n_!("Polish"),
        "cs" | "cze" | "ces" => n_!("Czech"),
        "sk" | "slo" | "slk" => n_!("Slovak"),
        "hu" | "hun" => n_!("Hungarian"),
        "ru" | "rus" => n_!("Russian"),
        "uk" | "ukr" => n_!("Ukrainian"),
        "el" | "gre" | "ell" => n_!("Greek"),
        "tr" | "tur" => n_!("Turkish"),
        "ar" | "ara" => n_!("Arabic"),
        "he" | "heb" => n_!("Hebrew"),
        "hi" | "hin" => n_!("Hindi"),
        "ja" | "jpn" => n_!("Japanese"),
        "zh" | "chi" | "zho" => n_!("Chinese"),
        "ko" | "kor" => n_!("Korean"),
        _ => return Some(code),
    };
    Some(gettext(name))
}

/// A `FourCC` as printable text (other bytes as `?`), trimmed.
pub(super) fn fourcc_text(fourcc: [u8; 4]) -> String {
    fourcc
        .iter()
        .map(|&byte| {
            if byte.is_ascii_graphic() || byte == b' ' {
                char::from(byte)
            } else {
                '?'
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The codec of a video `FourCC` (AVI `biCompression`/`fccHandler`,
/// Matroska `V_MS/VFW/FOURCC`); unknown ones as text. `None` for an empty
/// code.
pub(super) fn video_fourcc_name(fourcc: [u8; 4]) -> Option<String> {
    if fourcc == [0; 4] {
        return Some(gettext("Uncompressed"));
    }
    let mut upper = fourcc;
    upper.make_ascii_uppercase();
    let name = match &upper {
        b"H264" | b"X264" | b"AVC1" | b"DAVC" | b"VSSH" => "H.264 (AVC)",
        b"HEVC" | b"H265" | b"HVC1" | b"HEV1" | b"X265" => "H.265 (HEVC)",
        b"XVID" | b"DIVX" | b"DX50" | b"MP4V" | b"FMP4" | b"M4S2" | b"MP4S" | b"3IV2" => {
            "MPEG-4 Visual"
        }
        b"DIV3" | b"MP43" | b"DIV4" => "Microsoft MPEG-4 v3",
        b"MP42" => "Microsoft MPEG-4 v2",
        b"MPG1" => "MPEG-1 Video",
        b"MPG2" | b"MPEG" | b"MX5P" => "MPEG-2 Video",
        b"MJPG" | b"AVRN" | b"JPEG" | b"DMB1" => "Motion JPEG",
        b"WMV1" => "Windows Media Video 7",
        b"WMV2" => "Windows Media Video 8",
        b"WMV3" => "Windows Media Video 9",
        b"WVC1" | b"WMVA" => "VC-1",
        b"VP80" => "VP8",
        b"VP90" => "VP9",
        b"AV01" => "AV1",
        b"FFV1" => "FFV1",
        b"HFYU" => "HuffYUV",
        b"CVID" => "Cinepak",
        b"IV31" | b"IV32" => "Indeo 3",
        b"IV41" => "Indeo 4",
        b"IV50" => "Indeo 5",
        b"DVSD" | b"DV25" | b"DV50" | b"DVHD" => "DV",
        b"H263" | b"S263" | b"U263" => "H.263",
        b"MSVC" | b"CRAM" | b"WHAM" => "Microsoft Video 1",
        b"RLE " | b"MRLE" | b"\x01\0\0\0" | b"\x02\0\0\0" => "RLE",
        b"I420" | b"IYUV" | b"YV12" | b"YUY2" | b"UYVY" | b"YV16" | b"NV12" => {
            n_!("Uncompressed YUV")
        }
        b"\x03\0\0\0" => n_!("Uncompressed"),
        b"THEO" => "Theora",
        b"APCN" | b"APCH" | b"APCS" | b"APCO" | b"AP4H" => "Apple ProRes",
        b"CFHD" => "CineForm",
        b"DNXH" | b"AVDN" => "DNxHD",
        b"MAGY" => "MagicYUV",
        b"UTVD" | b"ULY0" | b"ULY2" | b"ULH0" | b"ULH2" | b"ULRG" | b"ULRA" => "Ut Video",
        b"LAGS" => "Lagarith",
        b"TSCC" => "TechSmith",
        _ => {
            let text = fourcc_text(fourcc);
            return (!text.is_empty()).then_some(text);
        }
    };
    Some(gettext(name))
}

/// The codec of a WAVE format tag (AVI `strf`, Matroska `A_MS/ACM`).
pub(super) fn wave_format_name(tag: u16) -> String {
    let name = match tag {
        0x0001 => "PCM",
        0x0002 => "Microsoft ADPCM",
        0x0003 => n_!("PCM (floating point)"),
        0x0006 => "A-law",
        0x0007 => "µ-law",
        0x0011 => "IMA ADPCM",
        0x0031 => "GSM 6.10",
        0x0050 => "MPEG audio",
        0x0055 => "MP3",
        0x00FF | 0x1600 | 0x1610 | 0x706D | 0x4143 | 0xA106 => "AAC",
        0x0160 | 0x0161 => "Windows Media Audio",
        0x0162 => "Windows Media Audio Pro",
        0x0163 => "Windows Media Audio Lossless",
        0x2000 => "AC-3",
        0x2001 => "DTS",
        0x674F..=0x6751 | 0x676F..=0x6771 => "Vorbis",
        0x704F => "Opus",
        0xF1AC => "FLAC",
        // Translators: {tag} is a hexadecimal audio format number such as 0x0161.
        _ => return gettext("Format 0x{tag}").fill(&[("tag", &format!("{tag:04X}"))]),
    };
    gettext(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_and_aspects() {
        assert_eq!(language_name("eng").as_deref(), Some("English"));
        assert_eq!(language_name("de-CH").as_deref(), Some("German"));
        assert_eq!(language_name("und"), None);
        assert_eq!(language_name(""), None);
        assert_eq!(language_name("tlh").as_deref(), Some("tlh"));
        assert_eq!(aspect_text(16.0 / 9.0), "16:9");
        assert_eq!(aspect_text(1.333), "4:3");
        assert_eq!(aspect_text(2.39), "2.39:1");
    }

    #[test]
    fn overall_bitrate_is_bounded() {
        assert_eq!(
            overall_bitrate(1_000_000, Duration::from_secs(8)),
            Some(1_000_000)
        );
        assert_eq!(overall_bitrate(u64::MAX, Duration::from_millis(1)), None);
        assert_eq!(overall_bitrate(10, Duration::from_nanos(10)), None);
    }

    #[test]
    fn several_tracks_get_numbered_groups() {
        let mut info = MediaInfo::new("Test");
        info.add_track(MediaTrack::new(TrackKind::Video));
        for _ in 0..20 {
            let mut track = MediaTrack::new(TrackKind::Audio);
            track.codec = Some("Opus".to_owned());
            info.add_track(track);
        }
        let metadata = info.into_metadata();
        assert!(metadata.group("Audio 1").is_some());
        assert!(metadata.group("Audio 16").is_some());
        assert!(metadata.group("Audio").is_none());
        assert_eq!(metadata.kind, MetadataKind::Video);
    }
}
