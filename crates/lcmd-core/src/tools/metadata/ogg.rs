//! Ogg files with Theora video (`.ogv`): the first packet of each stream's
//! beginning-of-stream page gives the Theora picture size, frame rate and
//! pixel aspect, and the Vorbis, Opus, FLAC and Speex channels and sample
//! rates (Kate subtitles with their language). Ogg files without Theora are
//! audio and handled by `lofty` (see `audio.rs`).
//!
//! Not read: the duration (it needs the last page of each stream).
//!
//! Bounds: only the beginning-of-stream pages at the start of the file are
//! visited, at most [`MAX_PAGES`]; of each, the page header, its segment table
//! and at most [`MAX_PACKET`] bytes of the first packet are read.

use std::io::{self, Seek, SeekFrom};

use super::media::{MediaInfo, MediaTrack, TrackKind};
use super::{Budget, Metadata, be_u16, be_u32, le_u32, read_capped, read_up_to};

const MAX_PAGES: usize = 32;
const MAX_PACKET: u64 = 64;

/// An Ogg page whose first bytes include a Theora identification header.
pub(super) fn detect(header: &[u8]) -> bool {
    header.starts_with(b"OggS") && header.windows(7).any(|window| window == b"\x80theora")
}

pub(super) fn extract(source: &mut Budget<'_>) -> Option<Metadata> {
    let end = source.seek(SeekFrom::End(0)).ok()?;
    let mut info = MediaInfo::new("Ogg");
    info.file_size = Some(end);
    // A truncated or malformed file still reports what was found.
    let _ = walk(source, end, &mut info);
    Some(info.into_metadata())
}

fn walk(src: &mut Budget<'_>, end: u64, info: &mut MediaInfo) -> io::Result<()> {
    let mut pos = 0_u64;
    for _ in 0..MAX_PAGES {
        if pos.checked_add(27).is_none_or(|head_end| head_end > end) {
            break;
        }
        src.seek(SeekFrom::Start(pos))?;
        let mut head = [0_u8; 27];
        if read_up_to(src, &mut head)? < 27 || &head[..4] != b"OggS" {
            break;
        }
        // Beginning-of-stream pages come first; stop at the first data page.
        if head[5] & 0x02 == 0 {
            break;
        }
        let mut table = [0_u8; 255];
        let segments = usize::from(head[26]);
        let table = table.get_mut(..segments).unwrap_or_default();
        if read_up_to(src, table)? < segments {
            break;
        }
        // The first packet ends at the first lacing value below 255.
        let count = table
            .iter()
            .position(|&lacing| lacing < 255)
            .map_or(table.len(), |last| last + 1);
        let first_packet: u64 = table
            .iter()
            .take(count)
            .map(|&lacing| u64::from(lacing))
            .sum();
        let packet = read_capped(src, first_packet.min(MAX_PACKET))?;
        if let Some(track) = stream_track(&packet) {
            info.add_track(track);
        }
        let body: u64 = table.iter().map(|&lacing| u64::from(lacing)).sum();
        pos = pos
            .saturating_add(27 + segments as u64)
            .saturating_add(body);
    }
    Ok(())
}

fn be_u24(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(3)?)?;
    Some(
        bytes
            .iter()
            .fold(0, |acc, &byte| (acc << 8) | u32::from(byte)),
    )
}

/// The track described by a stream's first packet.
fn stream_track(packet: &[u8]) -> Option<MediaTrack> {
    if packet.starts_with(b"\x80theora") {
        let mut track = MediaTrack::new(TrackKind::Video);
        track.codec = Some("Theora".to_owned());
        let picture = (be_u24(packet, 14), be_u24(packet, 17));
        let blocks = (be_u16(packet, 10), be_u16(packet, 12));
        let (width, height) = match (picture, blocks) {
            ((Some(w), Some(h)), _) if w > 0 && h > 0 => (u64::from(w), u64::from(h)),
            (_, (Some(w), Some(h))) => (u64::from(w) * 16, u64::from(h) * 16),
            _ => (0, 0),
        };
        track.width = width;
        track.height = height;
        if let (Some(num), Some(den)) = (be_u32(packet, 22), be_u32(packet, 26))
            && num > 0
            && den > 0
        {
            track.frame_rate = Some(f64::from(num) / f64::from(den));
        }
        if let (Some(par_w), Some(par_h)) = (be_u24(packet, 30), be_u24(packet, 33))
            && par_w > 0
            && par_h > 0
        {
            track.display_width = width.saturating_mul(par_w.into());
            track.display_height = height.saturating_mul(par_h.into());
        }
        track.bit_depth = 8;
        return Some(track);
    }
    let mut track = MediaTrack::new(TrackKind::Audio);
    if packet.starts_with(b"\x01vorbis") {
        track.codec = Some("Vorbis".to_owned());
        track.channels = packet.get(11).map_or(0, |&channels| channels.into());
        track.sample_rate = le_u32(packet, 12).unwrap_or(0);
    } else if packet.starts_with(b"OpusHead") {
        track.codec = Some("Opus".to_owned());
        track.channels = packet.get(9).map_or(0, |&channels| channels.into());
        track.sample_rate = 48_000;
    } else if packet.starts_with(b"\x7fFLAC") {
        track.codec = Some("FLAC".to_owned());
        if let (Some(&a), Some(&b), Some(&c)) = (packet.get(27), packet.get(28), packet.get(29)) {
            track.sample_rate = (u32::from(a) << 12) | (u32::from(b) << 4) | (u32::from(c) >> 4);
            track.channels = u32::from((c >> 1) & 7) + 1;
        }
    } else if packet.starts_with(b"Speex   ") {
        track.codec = Some("Speex".to_owned());
        track.sample_rate = le_u32(packet, 36).unwrap_or(0);
        track.channels = le_u32(packet, 48).unwrap_or(0);
    } else if packet.starts_with(b"\x80kate\0\0\0") {
        let mut track = MediaTrack::new(TrackKind::Subtitle);
        track.codec = Some("Kate".to_owned());
        let language = packet.get(32..48).unwrap_or_default();
        let language = language.split(|&byte| byte == 0).next().unwrap_or_default();
        track.language = Some(String::from_utf8_lossy(language).into_owned());
        return Some(track);
    } else {
        return None;
    }
    Some(track)
}
