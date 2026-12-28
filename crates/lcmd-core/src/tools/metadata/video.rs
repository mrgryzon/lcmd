//! MP4/QuickTime (ISO base media) video: a small box walker for duration,
//! dimensions, frame rate, codecs and track languages, shown through the
//! shared media model (`media.rs`); tags and the encoder come from `lofty`.
//! Files without a video track are described as MPEG-4 audio.
//!
//! Bounds: at most [`MetadataLimits::max_boxes`] boxes, nesting depth 8, box
//! sizes clamped to their parent, and every box payload is read through
//! [`read_capped`] with a small cap, so a declared size never becomes an
//! allocation.

use crate::n_;
use std::io::{self, Seek, SeekFrom};
use std::time::Duration;

use lofty::file::{FileType, TaggedFileExt};
use lofty::tag::ItemKey;

use super::media::{MediaInfo, MediaTrack, TrackKind, fourcc_text};
use super::{
    Budget, Metadata, MetadataGroup, MetadataKind, MetadataLimits, MetadataValue, audio, be_u16,
    be_u32, be_u64, read_capped, read_up_to,
};

const MAX_DEPTH: usize = 8;
/// Bytes of a `stts` box read for the frame rate (8 bytes per entry).
const MAX_STTS_BYTES: u64 = 256 * 1024;

#[derive(Default)]
struct Track {
    handler: [u8; 4],
    width: u32,
    height: u32,
    timescale: u32,
    duration: u64,
    codec: Option<[u8; 4]>,
    entry_width: u16,
    entry_height: u16,
    channels: u32,
    sample_rate: f64,
    sample_count: u64,
    sample_ticks: u64,
    language: Option<String>,
}

#[derive(Default)]
struct Walker {
    boxes_left: usize,
    movie_timescale: u32,
    movie_duration: u64,
    tracks: Vec<Track>,
}

pub(super) fn extract(
    source: &mut Budget<'_>,
    header: &[u8],
    extension: &str,
    limits: &MetadataLimits,
) -> Option<Metadata> {
    let mut walker = Walker {
        boxes_left: limits.max_boxes,
        ..Walker::default()
    };
    let end = source.seek(SeekFrom::End(0)).ok()?;
    // A truncated or malformed file still reports what was found.
    let _ = walker.walk(source, 0, end, 0);
    let brand = (header.get(4..8) == Some(b"ftyp"))
        .then(|| header.get(8..12))
        .flatten();
    let video = walker.tracks.iter().find(|track| &track.handler == b"vide");
    let sound = walker.tracks.iter().find(|track| &track.handler == b"soun");
    let audio_brand = brand.is_some_and(|brand| {
        brand.starts_with(b"M4A") || brand.starts_with(b"M4B") || brand.starts_with(b"M4P")
    });
    if video.is_none()
        && (sound.is_some() || audio_brand || matches!(extension, "m4a" | "m4b" | "m4p" | "m4r"))
    {
        return Some(audio_only(source, &walker, sound));
    }

    let mut info = MediaInfo::new(container_name(brand, extension));
    info.file_size = Some(end);
    info.duration = duration_of(walker.movie_duration, walker.movie_timescale)
        .or_else(|| video.and_then(|track| duration_of(track.duration, track.timescale)));
    for track in &walker.tracks {
        if let Some(track) = media_track(track) {
            info.add_track(track);
        }
    }
    let tagged = audio::read_tagged(source, extension, Some(FileType::Mp4));
    info.encoder = tagged
        .as_ref()
        .and_then(|tagged| tagged.primary_tag().or_else(|| tagged.first_tag()))
        .and_then(|tag| tag.get_string(ItemKey::EncoderSoftware))
        .map(str::to_owned);
    let mut metadata = info.into_metadata();
    // An MP4 with only subtitle or unknown tracks is still a video file.
    metadata.kind = MetadataKind::Video;
    if let Some(tags) = tagged.as_ref().and_then(audio::tags_group) {
        metadata.push_group(tags);
    }
    Some(metadata)
}

fn media_track(track: &Track) -> Option<MediaTrack> {
    let kind = match &track.handler {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        b"sbtl" | b"subt" | b"text" | b"clcp" => TrackKind::Subtitle,
        _ => return None,
    };
    let mut media = MediaTrack::new(kind);
    media.codec = track.codec.map(codec_name);
    media.language.clone_from(&track.language);
    match kind {
        TrackKind::Video => {
            (media.width, media.height) = if track.width > 0 && track.height > 0 {
                (u64::from(track.width), u64::from(track.height))
            } else {
                (u64::from(track.entry_width), u64::from(track.entry_height))
            };
            if track.sample_ticks > 0 && track.timescale > 0 && track.sample_count > 0 {
                media.frame_rate = Some(
                    track.sample_count as f64 * f64::from(track.timescale)
                        / track.sample_ticks as f64,
                );
            }
        }
        TrackKind::Audio => {
            media.channels = track.channels;
            if track.sample_rate >= 1.0 && track.sample_rate < 10_000_000.0 {
                // In range of u32 by the check above.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let rate = track.sample_rate.round() as u32;
                media.sample_rate = rate;
            }
        }
        TrackKind::Subtitle => {}
    }
    Some(media)
}

/// An MPEG-4 file without video: lofty's properties and tags, or ours.
fn audio_only(source: &mut Budget<'_>, walker: &Walker, sound: Option<&Track>) -> Metadata {
    let mut audio = MetadataGroup::new(n_!("Audio"));
    audio.push(
        "audio.format",
        n_!("Format"),
        MetadataValue::Text("MPEG-4 audio".to_owned()),
    );
    let tagged = audio::read_tagged(source, "m4a", Some(FileType::Mp4));
    if let Some(tagged) = &tagged {
        audio::push_properties(tagged, &mut audio);
    } else if let Some(duration) = duration_of(walker.movie_duration, walker.movie_timescale) {
        audio.push(
            "audio.duration",
            n_!("Duration"),
            MetadataValue::Duration(duration),
        );
    }
    if let Some(track) = sound {
        if let Some(codec) = track.codec {
            audio.push(
                "audio.codec",
                n_!("Codec"),
                MetadataValue::Text(codec_name(codec)),
            );
        }
        if tagged.is_none() {
            push_sound_details(track, &mut audio);
        }
    }
    let mut metadata = Metadata {
        kind: MetadataKind::Audio,
        groups: vec![audio],
    };
    if let Some(tags) = tagged.as_ref().and_then(audio::tags_group) {
        metadata.push_group(tags);
    }
    metadata
}

fn push_sound_details(track: &Track, audio: &mut MetadataGroup) {
    if track.sample_rate >= 1.0 && track.sample_rate < 10_000_000.0 {
        // In range of u32 by the check above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rate = track.sample_rate.round() as u32;
        audio.push(
            "audio.sample_rate",
            n_!("Sample rate"),
            MetadataValue::SampleRate(rate),
        );
    }
    if track.channels > 0 && track.channels < 1024 {
        audio.push(
            "audio.channels",
            n_!("Channels"),
            MetadataValue::Channels(track.channels),
        );
    }
}

fn duration_of(units: u64, timescale: u32) -> Option<Duration> {
    if timescale == 0 || units == 0 || units == u64::MAX || units == u64::from(u32::MAX) {
        return None;
    }
    let timescale = u64::from(timescale);
    let nanos = u128::from(units % timescale) * 1_000_000_000 / u128::from(timescale);
    // nanos < 1e9 because the remainder is below the timescale.
    Some(Duration::new(
        units / timescale,
        u32::try_from(nanos).unwrap_or(0),
    ))
}

fn container_name(brand: Option<&[u8]>, extension: &str) -> &'static str {
    match brand {
        None | Some(b"qt  ") => "QuickTime",
        Some(brand) if brand.starts_with(b"3g") => "3GPP",
        Some(brand) if brand.starts_with(b"M4V") => "M4V",
        _ if extension == "mov" => "QuickTime",
        _ if extension == "m4v" => "M4V",
        _ => "MP4",
    }
}

fn codec_name(fourcc: [u8; 4]) -> String {
    let name = match &fourcc {
        b"avc1" | b"avc2" | b"avc3" | b"avc4" => "H.264 (AVC)",
        b"hvc1" | b"hev1" => "H.265 (HEVC)",
        b"vvc1" | b"vvi1" => "H.266 (VVC)",
        b"av01" => "AV1",
        b"vp08" => "VP8",
        b"vp09" => "VP9",
        b"mp4v" => "MPEG-4 Visual",
        b"s263" | b"h263" => "H.263",
        b"jpeg" | b"mjpa" | b"mjpb" => "Motion JPEG",
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "Apple ProRes",
        b"mp4a" => "AAC",
        b"ac-3" => "AC-3",
        b"ec-3" => "E-AC-3",
        b"Opus" => "Opus",
        b"fLaC" => "FLAC",
        b"alac" => "Apple Lossless",
        b".mp3" => "MP3",
        b"samr" => "AMR",
        b"lpcm" | b"sowt" | b"twos" | b"in24" | b"in32" | b"fl32" | b"fl64" | b"raw " => "PCM",
        b"dtsc" | b"dtsh" | b"dtsl" | b"dtse" => "DTS",
        b"tx3g" | b"text" => "Timed text",
        b"wvtt" => "WebVTT",
        b"stpp" => "TTML",
        b"c608" => "CEA-608",
        b"c708" => "CEA-708",
        _ => return fourcc_text(fourcc),
    };
    name.to_owned()
}

impl Walker {
    fn walk(&mut self, src: &mut Budget<'_>, start: u64, end: u64, depth: usize) -> io::Result<()> {
        let mut pos = start;
        // Every box header must fit inside the parent: `pos + 8 <= end`
        // here, `pos + 16 <= end` for a 64-bit size below.
        while pos.checked_add(8).is_some_and(|head_end| head_end <= end) && self.boxes_left > 0 {
            self.boxes_left -= 1;
            src.seek(SeekFrom::Start(pos))?;
            let mut head = [0_u8; 16];
            if read_up_to(src, &mut head[..8])? < 8 {
                return Ok(());
            }
            let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
            let (size, header_len) = match be_u32(&head, 0).unwrap_or(0) {
                0 => (end - pos, 8),
                1 => {
                    if pos.checked_add(16).is_none_or(|head_end| head_end > end)
                        || read_up_to(src, &mut head[8..16])? < 8
                    {
                        return Ok(());
                    }
                    (be_u64(&head, 8).unwrap_or(0), 16)
                }
                size => (u64::from(size), 8),
            };
            if size < header_len {
                return Ok(());
            }
            let box_end = pos.saturating_add(size).min(end);
            let Some(body) = pos.checked_add(header_len).filter(|body| *body <= box_end) else {
                return Ok(());
            };
            let body_len = box_end - body;
            match &kind {
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" if depth < MAX_DEPTH => {
                    if &kind == b"trak" {
                        self.tracks.push(Track::default());
                    }
                    self.walk(src, body, box_end, depth + 1)?;
                    if &kind == b"moov" {
                        return Ok(());
                    }
                }
                b"mvhd" => {
                    let data = read_capped(src, body_len.min(32))?;
                    if let Some((timescale, duration)) = media_header(&data) {
                        self.movie_timescale = timescale;
                        self.movie_duration = duration;
                    }
                }
                b"tkhd" => {
                    let data = read_capped(src, body_len.min(96))?;
                    if let Some(track) = self.tracks.last_mut() {
                        let offset = if data.first() == Some(&1) { 88 } else { 76 };
                        track.width = be_u32(&data, offset).unwrap_or(0) >> 16;
                        track.height = be_u32(&data, offset + 4).unwrap_or(0) >> 16;
                    }
                }
                b"mdhd" => {
                    let data = read_capped(src, body_len.min(36))?;
                    if let (Some(track), Some((timescale, duration))) =
                        (self.tracks.last_mut(), media_header(&data))
                    {
                        track.timescale = timescale;
                        track.duration = duration;
                        track.language = media_language(&data);
                    }
                }
                b"hdlr" => {
                    let data = read_capped(src, body_len.min(12))?;
                    if let (Some(track), Some(handler)) = (self.tracks.last_mut(), data.get(8..12))
                    {
                        track.handler.copy_from_slice(handler);
                    }
                }
                b"stsd" => {
                    let data = read_capped(src, body_len.min(64))?;
                    if let Some(track) = self.tracks.last_mut() {
                        sample_description(&data, track);
                    }
                }
                b"stts" => {
                    let data = read_capped(src, body_len.min(MAX_STTS_BYTES))?;
                    if let Some(track) = self.tracks.last_mut() {
                        time_to_sample(&data, track);
                    }
                }
                _ => {}
            }
            pos = box_end;
        }
        Ok(())
    }
}

/// `mvhd`/`mdhd`: (timescale, duration) for version 0 and 1.
fn media_header(data: &[u8]) -> Option<(u32, u64)> {
    match data.first()? {
        0 => Some((be_u32(data, 12)?, u64::from(be_u32(data, 16)?))),
        1 => Some((be_u32(data, 20)?, be_u64(data, 24)?)),
        _ => None,
    }
}

/// `mdhd`: the packed ISO 639-2/T language (three 5-bit letters).
fn media_language(data: &[u8]) -> Option<String> {
    let offset = if data.first() == Some(&1) { 32 } else { 20 };
    let packed = be_u16(data, offset)?;
    let letters: String = [10_u16, 5, 0]
        .iter()
        .filter_map(|shift| u8::try_from((packed >> shift) & 0x1F).ok())
        .map(|letter| letter + 0x60)
        .filter(u8::is_ascii_lowercase)
        .map(char::from)
        .collect();
    (letters.len() == 3).then_some(letters)
}

/// The first entry of `stsd`: codec, and coded size or audio format.
fn sample_description(data: &[u8], track: &mut Track) {
    let Some(codec) = data.get(12..16) else {
        return;
    };
    let mut fourcc = [0; 4];
    fourcc.copy_from_slice(codec);
    track.codec = Some(fourcc);
    match &track.handler {
        b"vide" => {
            track.entry_width = be_u16(data, 40).unwrap_or(0);
            track.entry_height = be_u16(data, 42).unwrap_or(0);
        }
        b"soun" => {
            if be_u16(data, 24) == Some(2) {
                // QuickTime sound description version 2.
                track.sample_rate = data
                    .get(48..56)
                    .and_then(|bytes| bytes.try_into().ok())
                    .map_or(0.0, f64::from_be_bytes);
                track.channels = be_u32(data, 56).unwrap_or(0);
            } else {
                track.channels = be_u16(data, 32).map_or(0, u32::from);
                track.sample_rate = f64::from(be_u32(data, 40).unwrap_or(0) >> 16);
            }
        }
        _ => {}
    }
}

/// `stts`: total samples and their total duration, for the frame rate.
fn time_to_sample(data: &[u8], track: &mut Track) {
    let Some(count) = be_u32(data, 4) else {
        return;
    };
    let available = data.len().saturating_sub(8) / 8;
    let entries = usize::try_from(count).unwrap_or(usize::MAX).min(available);
    for index in 0..entries {
        let offset = 8 + index * 8;
        let (Some(samples), Some(delta)) = (be_u32(data, offset), be_u32(data, offset + 4)) else {
            break;
        };
        track.sample_count = track.sample_count.saturating_add(samples.into());
        track.sample_ticks = track
            .sample_ticks
            .saturating_add(u64::from(samples) * u64::from(delta));
    }
}
