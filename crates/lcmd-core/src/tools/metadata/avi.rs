//! AVI (RIFF `AVI `): the main header `avih` (frames, size, µs per frame),
//! the `OpenDML` frame count `dmlh`, the stream lists `strl` with their headers
//! `strh` (type, rate, length), formats `strf` (`BITMAPINFOHEADER` →
//! codec and size, `WAVEFORMATEX` → codec, channels, sample rate) and names
//! `strn`, and the `INFO` list (title, software).
//!
//! Bounds: at most [`MetadataLimits::max_boxes`] chunks, nesting depth 4,
//! chunk sizes clamped to their parent (a RIFF size of 0 means "to the end of
//! the file"), odd sizes padded to even, every payload read through
//! [`read_capped`] with a small cap. The walk stops at the `movi` list.

use std::io::{self, Seek, SeekFrom};
use std::time::Duration;

use super::media::{
    MediaInfo, MediaTrack, TrackKind, fourcc_text, video_fourcc_name, wave_format_name,
};
use super::{Budget, Metadata, MetadataLimits, bytes_at, le_u16, le_u32, read_capped, read_up_to};

const MAX_DEPTH: usize = 4;
const MAX_STREAMS: usize = super::media::MAX_TRACKS;
const MAX_TEXT: u64 = 1024;

pub(super) fn detect(header: &[u8]) -> bool {
    header.starts_with(b"RIFF") && header.get(8..12) == Some(b"AVI ")
}

#[derive(Default)]
struct Stream {
    kind: [u8; 4],
    handler: [u8; 4],
    scale: u32,
    rate: u32,
    length: u32,
    format: Vec<u8>,
    name: Option<String>,
}

#[derive(Default)]
struct Walker {
    chunks_left: usize,
    micros_per_frame: u32,
    total_frames: u32,
    width: u32,
    height: u32,
    odml_frames: u32,
    streams: Vec<Stream>,
    in_stream: bool,
    title: Option<String>,
    software: Option<String>,
    done: bool,
}

pub(super) fn extract(source: &mut Budget<'_>, limits: &MetadataLimits) -> Option<Metadata> {
    let file_end = source.seek(SeekFrom::End(0)).ok()?;
    source.seek(SeekFrom::Start(0)).ok()?;
    let mut head = [0_u8; 12];
    if read_up_to(source, &mut head).ok()? < 12 {
        return Some(MediaInfo::new("AVI").into_metadata());
    }
    let riff_end = match le_u32(&head, 4) {
        Some(0) | None => file_end,
        Some(size) => 8_u64.saturating_add(size.into()).min(file_end),
    };
    let mut walker = Walker {
        chunks_left: limits.max_boxes,
        ..Walker::default()
    };
    // A truncated or malformed file still reports what was found.
    let _ = walker.walk(source, 12, riff_end, 0);
    let mut info = walker.into_info();
    info.file_size = Some(file_end);
    Some(info.into_metadata())
}

impl Walker {
    fn walk(&mut self, src: &mut Budget<'_>, start: u64, end: u64, depth: usize) -> io::Result<()> {
        let mut pos = start;
        while !self.done
            && pos.checked_add(8).is_some_and(|head_end| head_end <= end)
            && self.chunks_left > 0
        {
            self.chunks_left -= 1;
            src.seek(SeekFrom::Start(pos))?;
            let mut head = [0_u8; 12];
            let want = usize::try_from((end - pos).min(12)).unwrap_or(12);
            let got = read_up_to(src, &mut head[..want])?;
            let head = head.get(..got).unwrap_or_default();
            let (Some(kind), Some(size)) = (bytes_at::<4>(head, 0), le_u32(head, 4)) else {
                return Ok(());
            };
            let body = pos + 8;
            let chunk_end = body.saturating_add(size.into()).min(end);
            let body_len = chunk_end - body;
            if &kind == b"LIST" {
                let list = bytes_at::<4>(head, 8);
                match list.as_ref() {
                    Some(b"movi") => {
                        self.done = true;
                        return Ok(());
                    }
                    Some(b"strl") if depth < MAX_DEPTH => {
                        self.in_stream = self.streams.len() < MAX_STREAMS;
                        if self.in_stream {
                            self.streams.push(Stream::default());
                        }
                        self.walk(src, body + 4, chunk_end, depth + 1)?;
                        self.in_stream = false;
                    }
                    Some(b"hdrl" | b"INFO" | b"odml") if depth < MAX_DEPTH && body_len >= 4 => {
                        self.walk(src, body + 4, chunk_end, depth + 1)?;
                    }
                    _ => {}
                }
            } else {
                src.seek(SeekFrom::Start(body))?;
                self.chunk(src, kind, body_len)?;
            }
            // Chunks are padded to an even size.
            pos = chunk_end.saturating_add(u64::from(size & 1));
            if chunk_end >= end {
                break;
            }
        }
        Ok(())
    }

    fn chunk(&mut self, src: &mut Budget<'_>, kind: [u8; 4], len: u64) -> io::Result<()> {
        let stream = if self.in_stream {
            self.streams.last_mut()
        } else {
            None
        };
        match &kind {
            b"avih" => {
                let data = read_capped(src, len.min(56))?;
                self.micros_per_frame = le_u32(&data, 0).unwrap_or(0);
                self.total_frames = le_u32(&data, 16).unwrap_or(0);
                self.width = le_u32(&data, 32).unwrap_or(0);
                self.height = le_u32(&data, 36).unwrap_or(0);
            }
            b"dmlh" => {
                let data = read_capped(src, len.min(4))?;
                self.odml_frames = le_u32(&data, 0).unwrap_or(0);
            }
            b"strh" => {
                if let Some(stream) = stream {
                    let data = read_capped(src, len.min(36))?;
                    stream.kind = bytes_at(&data, 0).unwrap_or_default();
                    stream.handler = bytes_at(&data, 4).unwrap_or_default();
                    stream.scale = le_u32(&data, 20).unwrap_or(0);
                    stream.rate = le_u32(&data, 24).unwrap_or(0);
                    stream.length = le_u32(&data, 32).unwrap_or(0);
                }
            }
            b"strf" => {
                if let Some(stream) = stream {
                    stream.format = read_capped(src, len.min(40))?;
                }
            }
            b"strn" => {
                if let Some(stream) = stream {
                    stream.name = Some(read_text(src, len)?);
                }
            }
            b"INAM" => self.title = Some(read_text(src, len)?),
            b"ISFT" => self.software = Some(read_text(src, len)?),
            _ => {}
        }
        Ok(())
    }

    fn into_info(self) -> MediaInfo {
        let mut info = MediaInfo::new("AVI");
        info.title = self.title;
        info.encoder = self.software;
        let video = self.streams.iter().find(|stream| &stream.kind == b"vids");
        let stream_rate = video
            .filter(|stream| stream.scale > 0 && stream.rate > 0)
            .map(|stream| f64::from(stream.rate) / f64::from(stream.scale));
        let header_rate =
            (self.micros_per_frame > 0).then(|| 1e6 / f64::from(self.micros_per_frame));
        let frame_rate = stream_rate.or(header_rate);
        let frames = video
            .map(|stream| stream.length)
            .filter(|frames| *frames > 0)
            .or((self.odml_frames > 0).then_some(self.odml_frames))
            .unwrap_or(self.total_frames);
        info.duration = frame_rate
            .filter(|fps| *fps > 0.0 && frames > 0)
            .map(|fps| f64::from(frames) / fps)
            .filter(|secs| secs.is_finite() && *secs < 1e10)
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
        for stream in &self.streams {
            let track = match &stream.kind {
                b"vids" => {
                    let mut track = MediaTrack::new(TrackKind::Video);
                    let width = le_u32(&stream.format, 4).unwrap_or(0);
                    // Negative heights mean a top-down bitmap.
                    let height = le_u32(&stream.format, 8)
                        .map_or(0, |height| i32::from_le_bytes(height.to_le_bytes()))
                        .unsigned_abs();
                    let (width, height) = if width > 0 && height > 0 {
                        (width, height)
                    } else {
                        (self.width, self.height)
                    };
                    track.width = width.into();
                    track.height = height.into();
                    track.codec = bytes_at::<4>(&stream.format, 16)
                        .and_then(video_fourcc_name)
                        .or_else(|| video_fourcc_name(stream.handler));
                    track.frame_rate = stream_rate.or(header_rate);
                    track
                }
                b"auds" => {
                    let mut track = MediaTrack::new(TrackKind::Audio);
                    let tag = match le_u16(&stream.format, 0) {
                        Some(0xFFFE) => le_u16(&stream.format, 24),
                        tag => tag,
                    };
                    track.codec = tag.map(wave_format_name);
                    track.channels = le_u16(&stream.format, 2).map_or(0, u32::from);
                    track.sample_rate = le_u32(&stream.format, 4).unwrap_or(0);
                    if matches!(tag, Some(0x0001 | 0x0003)) {
                        track.bit_depth = le_u16(&stream.format, 14).map_or(0, u32::from);
                    }
                    track
                }
                b"txts" => {
                    let mut track = MediaTrack::new(TrackKind::Subtitle);
                    let handler = fourcc_text(stream.handler);
                    track.codec = (!handler.is_empty()).then_some(handler);
                    track
                }
                _ => continue,
            };
            let mut track = track;
            track.name.clone_from(&stream.name);
            info.add_track(track);
        }
        info
    }
}

fn read_text(src: &mut Budget<'_>, len: u64) -> io::Result<String> {
    let data = read_capped(src, len.min(MAX_TEXT))?;
    let data = data.split(|&byte| byte == 0).next().unwrap_or_default();
    Ok(String::from_utf8_lossy(data).into_owned())
}
