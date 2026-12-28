//! MPEG transport streams (`.ts`, `.m2ts`, `.mts`): the PAT and the first
//! program's PMT give the streams (stream type and descriptors → codec,
//! language); the picture size, aspect, frame rate and bit depth come from
//! the first H.264 SPS or MPEG-1/2 sequence header of each video stream.
//!
//! Not read: the duration (it needs the PCRs at the end of the stream), the
//! size of H.265/HEVC and other video (their parameter sets are not parsed),
//! and programs after the first (broadcast multiplexes list only those).
//!
//! Bounds: 188-byte packets (192 with the Blu-ray time code prefix) are read
//! in blocks from the first [`MAX_SCAN_BYTES`] bytes; PSI sections are
//! assembled up to [`MAX_SECTION`] bytes, video payload up to
//! [`MAX_ES_BUFFER`] bytes per stream (older bytes are dropped); at most
//! [`super::media::MAX_TRACKS`] streams. The scan ends early once the PMT
//! and every video stream's parameters are known. Without a PAT the file is
//! not described (the caller then treats it as text, e.g. TypeScript).

use std::io::{self, Seek, SeekFrom};

use super::h264::{self, MAX_SPS_BYTES, VideoParams};
use super::media::{MAX_TRACKS, MediaInfo, MediaTrack, TrackKind};
use super::{Budget, Metadata, be_u16, read_capped};

const MAX_SCAN_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SECTION: usize = 1024;
const MAX_ES_BUFFER: usize = 64 * 1024;
const PACKETS_PER_READ: usize = 256;
const SYNC: u8 = 0x47;
const PAYLOAD: usize = 188;

/// Packet size and the offset of the sync byte in a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    size: usize,
    offset: usize,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        size: 188,
        offset: 0,
    },
    Layout {
        size: 192,
        offset: 4,
    },
];

/// Sync bytes at the start of three packets; with a matching extension two
/// are enough for a file too short for three.
fn layout(header: &[u8], extension: &str) -> Option<Layout> {
    let sync_at = |at: usize| header.get(at) == Some(&SYNC);
    let hint = matches!(extension, "ts" | "m2ts" | "mts" | "m2t" | "trp");
    LAYOUTS.into_iter().find(|layout| {
        let third = layout.offset + 2 * layout.size;
        sync_at(layout.offset)
            && sync_at(layout.offset + layout.size)
            && (sync_at(third) || (hint && header.len() <= third))
    })
}

pub(super) fn detect(header: &[u8], extension: &str) -> bool {
    layout(header, extension).is_some()
}

/// How a video stream's parameters are found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    None,
    H264,
    Mpeg1,
    Mpeg2,
}

struct Stream {
    pid: u16,
    kind: TrackKind,
    codec: Option<String>,
    language: Option<String>,
    probe: Probe,
    params: Option<VideoParams>,
    started: bool,
    es: Vec<u8>,
    scan_from: usize,
}

#[derive(Default)]
struct Demux {
    pat: Option<Vec<u8>>,
    pmt: Option<Vec<u8>>,
    pmt_pid: Option<u16>,
    pmt_done: bool,
    streams: Vec<Stream>,
    bdav: bool,
}

pub(super) fn extract(source: &mut Budget<'_>, header: &[u8], extension: &str) -> Option<Metadata> {
    let layout = layout(header, extension)?;
    let file_end = source.seek(SeekFrom::End(0)).ok()?;
    let mut demux = Demux {
        bdav: layout.size == 192,
        ..Demux::default()
    };
    // A truncated or malformed stream still reports what was found.
    let _ = demux.scan(source, layout);
    // Without a PAT this is not a transport stream (or nothing can be said).
    demux.pmt_pid?;
    for stream in &mut demux.streams {
        if stream.params.is_none() {
            stream.params = find_params(stream, true);
        }
    }
    let mut info = MediaInfo::new(if demux.bdav { "M2TS" } else { "MPEG-TS" });
    info.file_size = Some(file_end);
    for stream in demux.streams {
        let mut track = MediaTrack::new(stream.kind);
        track.codec = stream.codec;
        track.language = stream.language;
        if let Some(params) = stream.params {
            track.width = params.width;
            track.height = params.height;
            if let Some((width, height)) = params.display {
                track.display_width = width;
                track.display_height = height;
            }
            track.frame_rate = params.frame_rate;
            track.bit_depth = params.bit_depth;
        }
        info.add_track(track);
    }
    Some(info.into_metadata())
}

impl Demux {
    fn scan(&mut self, src: &mut Budget<'_>, layout: Layout) -> io::Result<()> {
        let mut pos = 0_u64;
        let block = layout.size * PACKETS_PER_READ;
        while pos < MAX_SCAN_BYTES && !self.done() {
            src.seek(SeekFrom::Start(pos))?;
            let data = read_capped(src, block as u64)?;
            let packets = data.len() / layout.size;
            if packets == 0 {
                break;
            }
            for index in 0..packets {
                let start = index * layout.size + layout.offset;
                if let Some(packet) = data.get(start..start + PAYLOAD) {
                    self.packet(packet);
                }
            }
            pos = pos.saturating_add((packets * layout.size) as u64);
        }
        Ok(())
    }

    fn done(&self) -> bool {
        self.pmt_done
            && self
                .streams
                .iter()
                .all(|stream| stream.probe == Probe::None || stream.params.is_some())
    }

    fn packet(&mut self, packet: &[u8]) {
        let (Some(&sync), Some(&b1), Some(&b2), Some(&b3)) =
            (packet.first(), packet.get(1), packet.get(2), packet.get(3))
        else {
            return;
        };
        // Wrong sync or transport error indicator.
        if sync != SYNC || b1 & 0x80 != 0 {
            return;
        }
        let unit_start = b1 & 0x40 != 0;
        let pid = (u16::from(b1 & 0x1F) << 8) | u16::from(b2);
        let control = (b3 >> 4) & 3;
        if control & 1 == 0 {
            return;
        }
        let start = if control & 2 != 0 {
            packet.get(4).map_or(PAYLOAD, |&len| 5 + usize::from(len))
        } else {
            4
        };
        let Some(payload) = packet.get(start..) else {
            return;
        };
        if pid == 0 && self.pmt_pid.is_none() {
            if let Some(section) = assemble(&mut self.pat, payload, unit_start) {
                self.pmt_pid = parse_pat(&section);
            }
        } else if Some(pid) == self.pmt_pid && !self.pmt_done {
            if let Some(section) = assemble(&mut self.pmt, payload, unit_start) {
                self.pmt_done = self.parse_pmt(&section);
            }
        } else if self.pmt_done
            && let Some(stream) = self.streams.iter_mut().find(|stream| {
                stream.pid == pid && stream.probe != Probe::None && stream.params.is_none()
            })
        {
            feed(stream, payload, unit_start);
        }
    }

    /// Records the streams of a PMT; `false` if the section is not one.
    fn parse_pmt(&mut self, section: &[u8]) -> bool {
        if section.first() != Some(&0x02) {
            return false;
        }
        let Some(end) = section_end(section) else {
            return false;
        };
        let info_len = be_u16(section, 10).map_or(0, |len| usize::from(len & 0x0FFF));
        let mut at = 12 + info_len;
        while at + 5 <= end && self.streams.len() < MAX_TRACKS {
            let (Some(&stream_type), Some(pid), Some(es_len)) = (
                section.get(at),
                be_u16(section, at + 1),
                be_u16(section, at + 3),
            ) else {
                break;
            };
            let descriptors_end = (at + 5 + usize::from(es_len & 0x0FFF)).min(end);
            let descriptors = section.get(at + 5..descriptors_end).unwrap_or_default();
            if let Some(stream) = classify(stream_type, descriptors, self.bdav) {
                self.streams.push(Stream {
                    pid: pid & 0x1FFF,
                    ..stream
                });
            }
            at = descriptors_end;
        }
        true
    }
}

/// Collects a PSI section over packets; returns it once complete.
fn assemble(buffer: &mut Option<Vec<u8>>, payload: &[u8], unit_start: bool) -> Option<Vec<u8>> {
    if unit_start {
        let pointer = usize::from(*payload.first()?);
        *buffer = Some(payload.get(1 + pointer..)?.to_vec());
    } else if let Some(buffer) = buffer.as_mut() {
        buffer.extend_from_slice(payload);
    }
    let data = buffer.as_ref()?;
    let total = 3 + usize::from(be_u16(data, 1)? & 0x0FFF);
    if total > MAX_SECTION {
        *buffer = None;
        return None;
    }
    if data.len() < total {
        return None;
    }
    let section = data.get(..total)?.to_vec();
    *buffer = None;
    Some(section)
}

/// The end of a section's payload (before the CRC).
fn section_end(section: &[u8]) -> Option<usize> {
    let total = 3 + usize::from(be_u16(section, 1)? & 0x0FFF);
    total.checked_sub(4).filter(|end| *end <= section.len())
}

/// The PMT PID of the first program in a PAT.
fn parse_pat(section: &[u8]) -> Option<u16> {
    if section.first() != Some(&0x00) {
        return None;
    }
    let end = section_end(section)?;
    let mut at = 8;
    while at + 4 <= end {
        let program = be_u16(section, at)?;
        let pid = be_u16(section, at + 2)? & 0x1FFF;
        if program != 0 {
            return Some(pid);
        }
        at += 4;
    }
    None
}

/// The track for a PMT entry, or `None` for data streams.
fn classify(stream_type: u8, descriptors: &[u8], bdav: bool) -> Option<Stream> {
    use TrackKind::{Audio, Subtitle, Video};
    let mut language = None;
    let mut registration = None;
    let mut private = None;
    let mut at = 0;
    while let (Some(&tag), Some(&len)) = (descriptors.get(at), descriptors.get(at + 1)) {
        let data = descriptors
            .get(at + 2..at + 2 + usize::from(len))
            .unwrap_or_default();
        match tag {
            0x0A | 0x59 | 0x56 => {
                if let Some(code) = data.get(..3) {
                    language.get_or_insert_with(|| String::from_utf8_lossy(code).into_owned());
                }
                if tag == 0x59 {
                    private = Some((TrackKind::Subtitle, "DVB subtitles"));
                } else if tag == 0x56 {
                    private = Some((TrackKind::Subtitle, "Teletext"));
                }
            }
            0x05 => registration = data.get(..4),
            0x6A => private = Some((TrackKind::Audio, "AC-3")),
            0x7A => private = Some((TrackKind::Audio, "E-AC-3")),
            0x7B => private = Some((TrackKind::Audio, "DTS")),
            _ => {}
        }
        at += 2 + usize::from(len);
    }
    let (kind, codec, probe) = match stream_type {
        0x01 => (Video, "MPEG-1 Video", Probe::Mpeg1),
        0x02 => (Video, "MPEG-2 Video", Probe::Mpeg2),
        0x10 => (Video, "MPEG-4 Visual", Probe::None),
        0x1B => (Video, "H.264 (AVC)", Probe::H264),
        0x20 => (Video, "H.264 (MVC)", Probe::None),
        0x24 => (Video, "H.265 (HEVC)", Probe::None),
        0x33 => (Video, "H.266 (VVC)", Probe::None),
        0xEA => (Video, "VC-1", Probe::None),
        0x03 | 0x04 => (Audio, "MPEG audio", Probe::None),
        0x0F => (Audio, "AAC", Probe::None),
        0x11 => (Audio, "AAC (LATM)", Probe::None),
        0x80 if bdav => (Audio, "PCM", Probe::None),
        0x81 => (Audio, "AC-3", Probe::None),
        0x82 => (Audio, "DTS", Probe::None),
        0x83 => (Audio, "TrueHD", Probe::None),
        0x84 | 0x87 | 0xA1 => (Audio, "E-AC-3", Probe::None),
        0x85 | 0xA2 => (Audio, "DTS-HD", Probe::None),
        0x86 => (Audio, "DTS-HD Master Audio", Probe::None),
        0x90 => (Subtitle, "PGS", Probe::None),
        0x92 => (Subtitle, "HDMV text", Probe::None),
        0x06 => {
            let (kind, codec) = private.or_else(|| match registration? {
                b"AC-3" => Some((Audio, "AC-3")),
                b"EAC3" => Some((Audio, "E-AC-3")),
                b"DTS1" | b"DTS2" | b"DTS3" => Some((Audio, "DTS")),
                b"Opus" => Some((Audio, "Opus")),
                b"BSSD" => Some((Audio, "PCM")),
                b"HEVC" => Some((Video, "H.265 (HEVC)")),
                b"VC-1" => Some((Video, "VC-1")),
                _ => None,
            })?;
            (kind, codec, Probe::None)
        }
        _ => return None,
    };
    Some(Stream {
        pid: 0,
        kind,
        codec: Some(codec.to_owned()),
        language,
        probe,
        params: None,
        started: false,
        es: Vec::new(),
        scan_from: 0,
    })
}

/// Adds video payload from the first unit start on and looks for the
/// parameters.
fn feed(stream: &mut Stream, payload: &[u8], unit_start: bool) {
    if !stream.started {
        if !unit_start {
            return;
        }
        stream.started = true;
    }
    stream.es.extend_from_slice(payload);
    stream.params = find_params(stream, false);
    if stream.es.len() > MAX_ES_BUFFER {
        // Keep the tail: a parameter set may continue in the next packet.
        let cut = stream.es.len() - 2 * MAX_SPS_BYTES;
        stream.es.drain(..cut);
        stream.scan_from = stream.scan_from.saturating_sub(cut);
    }
}

/// Searches the buffered payload for a parameter set. Unless `last`, an SPS
/// that may still continue waits for more data (`scan_from` stays on it).
fn find_params(stream: &mut Stream, last: bool) -> Option<VideoParams> {
    let es = &stream.es;
    let mut at = stream.scan_from;
    while let Some(code_at) = find_start_code(es, at) {
        let code = *es.get(code_at + 3)?;
        let body = code_at + 4;
        match stream.probe {
            Probe::H264 if code & 0x9F == 0x07 => {
                let rest = es.get(body..).unwrap_or_default();
                let len = find_start_code(rest, 0);
                if len.is_none() && rest.len() < MAX_SPS_BYTES && !last {
                    stream.scan_from = code_at;
                    return None;
                }
                let nal = rest.get(..len.unwrap_or(rest.len())).unwrap_or(rest);
                if let Some(params) = h264::parse_sps(nal) {
                    return Some(params);
                }
            }
            Probe::Mpeg1 | Probe::Mpeg2 if code == 0xB3 => {
                let rest = es.get(body..).unwrap_or_default();
                if rest.len() < 4 && !last {
                    stream.scan_from = code_at;
                    return None;
                }
                if let Some(params) =
                    h264::parse_sequence_header(rest, stream.probe == Probe::Mpeg2)
                {
                    return Some(params);
                }
            }
            _ => {}
        }
        at = body;
    }
    stream.scan_from = es.len().saturating_sub(3);
    None
}

/// The index of the next `00 00 01` at or after `from`, followed by a byte.
fn find_start_code(data: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?
        .windows(4)
        .position(|window| window[..3] == [0, 0, 1])
        .map(|offset| from + offset)
}
