//! CD images as a CUE sheet with BIN track files, and raw CD images (`.bin`)
//! without a sheet: the sheet parser ([`sheet`]), the layout of the tracks in
//! their files ([`layout`]), and readers over the sectors of a track
//! ([`Sectors`]): the 2048 bytes of user data of each data sector (for the
//! ISO 9660 reader of [`super::iso`]) or the 2352 bytes of audio of each audio
//! sector (behind a generated WAV header, [`wav_header`]).
//!
//! A track spans from its `INDEX 01` to the next index of another track in the
//! same file (its pregap, `INDEX 00`, belongs to neither) or to the end of its
//! file. Byte offsets follow the sector sizes of the tracks, so a file may mix
//! modes of different sizes. Sync patterns, headers and EDC/ECC of data sectors
//! are not checked. Mode 2 sectors are read as Form 1 (2048 bytes of user data);
//! Form 2 sectors (Video CD streams) are not supported.
//!
//! Everything read from the sheet and the files is hostile: offsets are checked
//! with checked arithmetic against the file sizes before use.
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::n_;

use super::iso::{self, DiscKind};

pub mod sheet;

pub use sheet::{CueFile, CueIndex, CueSheet, CueTrack, FileType, TrackMode};

/// The size of a raw CD sector.
pub const RAW_SECTOR: u64 = 2352;
/// The user data of a data sector (Mode 1, Mode 2 Form 1).
pub const USER_SECTOR: u64 = 2048;
/// The audio bytes of an audio sector.
pub const AUDIO_SECTOR: u64 = 2352;
/// The sync pattern at the start of every raw data sector.
pub const SYNC: [u8; 12] = [
    0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00,
];
/// The size of the WAV header put in front of audio tracks.
pub const WAV_HEADER: u64 = 44;
/// The most sectors read from a track file at once.
const CACHE_SECTORS: u64 = 32;
/// The most chunks looked at in a WAVE file before its `data` chunk.
const MAX_WAVE_CHUNKS: usize = 64;

/// Why a CUE image cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum CueError {
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The sheet or a track file is malformed or unsupported; the text says how
    /// (marked for translation: translate with `gettext`).
    #[error("{}", crate::i18n::gettext(.0))]
    Invalid(Cow<'static, str>),
}

fn invalid(reason: &'static str) -> CueError {
    CueError::Invalid(Cow::Borrowed(reason))
}

/// Where the sectors of one track file are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackFile {
    /// Where the sectors start (the `data` chunk of a WAVE file, else 0).
    pub data_offset: u64,
    /// How many bytes of sectors there are.
    pub data_len: u64,
    /// Audio samples are big-endian (`MOTOROLA`).
    pub swap: bool,
}

impl TrackFile {
    /// A `BINARY` or `MOTOROLA` file of `len` bytes.
    pub fn binary(len: u64, kind: FileType) -> Self {
        Self {
            data_offset: 0,
            data_len: len,
            swap: kind == FileType::Motorola,
        }
    }

    /// The track file `reader` (`len` bytes) of type `kind`: a WAVE file must
    /// hold 16-bit stereo PCM at 44.1 kHz.
    pub fn open<R: Read + Seek + ?Sized>(
        reader: &mut R,
        len: u64,
        kind: FileType,
    ) -> Result<Self, CueError> {
        if kind != FileType::Wave {
            return Ok(Self::binary(len, kind));
        }
        let (data_offset, data_len) = wave_data(reader, len)?;
        Ok(Self {
            data_offset,
            data_len,
            swap: false,
        })
    }
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The offset and length of the PCM data of the WAVE file `reader` (`len`
/// bytes), which must be CD audio: 16-bit stereo PCM at 44.1 kHz.
pub fn wave_data<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
) -> Result<(u64, u64), CueError> {
    let not_cd = || {
        invalid(n_!(
            "a WAVE file of the cue sheet is not 16-bit stereo audio at 44.1 kHz"
        ))
    };
    let mut header = [0; 12];
    reader.seek(SeekFrom::Start(0))?;
    if len < 12 {
        return Err(not_cd());
    }
    reader.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Err(not_cd());
    }
    let mut at = 12_u64;
    let mut format_ok = false;
    for _ in 0..MAX_WAVE_CHUNKS {
        let end = at
            .checked_add(8)
            .filter(|end| *end <= len)
            .ok_or_else(not_cd)?;
        let mut chunk = [0; 8];
        reader.seek(SeekFrom::Start(at))?;
        reader.read_exact(&mut chunk)?;
        let size = u64::from(le32(&chunk, 4));
        if &chunk[..4] == b"data" {
            if !format_ok {
                return Err(not_cd());
            }
            // Writers that stream leave the size at 0 or the maximum.
            let available = len - end;
            let size = if size == 0 || size > available {
                available
            } else {
                size
            };
            return Ok((end, size));
        }
        if &chunk[..4] == b"fmt " {
            if size < 16 || end.checked_add(16).is_none_or(|fmt_end| fmt_end > len) {
                return Err(not_cd());
            }
            let mut fmt = [0; 16];
            reader.read_exact(&mut fmt)?;
            let tag = le16(&fmt, 0);
            format_ok = (tag == 1 || tag == 0xFFFE)
                && le16(&fmt, 2) == 2
                && le32(&fmt, 4) == 44_100
                && le16(&fmt, 14) == 16;
            if !format_ok {
                return Err(not_cd());
            }
        }
        // Chunks are padded to an even size.
        at = end
            .checked_add(size)
            .and_then(|next| next.checked_add(size & 1))
            .ok_or_else(not_cd)?;
    }
    Err(not_cd())
}

/// One track as it lies in its file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub number: u8,
    pub mode: TrackMode,
    /// The file it is in (an index into the sheet's files).
    pub file: usize,
    /// Where its first sector (`INDEX 01`) starts in the file.
    pub start: u64,
    /// How many whole sectors it has.
    pub sectors: u64,
    /// Audio samples are big-endian (`MOTOROLA`).
    pub swap: bool,
    pub title: Option<String>,
    pub performer: Option<String>,
}

impl Track {
    /// The bytes [`Track::reader`] yields: user data of a data track, the audio
    /// of an audio track.
    pub fn data_len(&self) -> u64 {
        self.sectors.saturating_mul(self.payload())
    }

    /// The size of the WAV file of an audio track.
    pub fn wav_len(&self) -> u64 {
        self.data_len().saturating_add(WAV_HEADER)
    }

    fn payload(&self) -> u64 {
        if self.mode.is_audio() {
            AUDIO_SECTOR
        } else {
            USER_SECTOR
        }
    }

    /// A reader over the user data (data track) or the audio (audio track; in
    /// little-endian samples) of the track in its file `inner`.
    pub fn reader<R: Read + Seek>(&self, inner: R) -> Sectors<R> {
        Sectors {
            inner,
            start: self.start,
            count: self.sectors,
            stride: self.mode.sector_size(),
            offset: self.mode.user_offset(),
            payload: self.payload(),
            swap: self.swap && self.mode.is_audio(),
            pos: 0,
            cache: Vec::new(),
            cache_first: 0,
            cache_count: 0,
        }
    }

    /// What the file system of a data track is, by its volume descriptors.
    pub fn disc_kind<R: Read + Seek>(&self, inner: R) -> io::Result<Option<DiscKind>> {
        if self.mode.is_audio() {
            return Ok(None);
        }
        let mut reader = self.reader(inner);
        let ids = iso::descriptor_ids(&mut reader, self.data_len())?;
        Ok(iso::classify(&ids))
    }
}

/// Where each track of `sheet` lies in its file (`files`, one per sheet file:
/// where its sectors are). Fails when a track lies beyond the end of its file.
pub fn layout(sheet: &CueSheet, files: &[TrackFile]) -> Result<Vec<Track>, CueError> {
    if files.len() != sheet.files.len() {
        return Err(invalid(n_!(
            "the cue sheet refers to a file that cannot be read"
        )));
    }
    let overflow = || {
        invalid(n_!(
            "a track of the cue sheet lies beyond the end of its file"
        ))
    };
    // Every index of every file in order, with the track it belongs to, and its
    // byte offset in the file's sectors.
    let mut points: Vec<(usize, CueIndex, u64)> = Vec::new();
    for (file, info) in files.iter().enumerate() {
        let mut previous: Option<(u64, u64)> = None; // (frame, offset)
        // The sectors before the first index of a file belong to the track
        // before (which started in an earlier file), else to the first one.
        let mut size_before = None;
        for (track_number, track) in sheet.tracks.iter().enumerate() {
            for index in track.indexes.iter().filter(|index| index.file == file) {
                let offset = match previous {
                    None => {
                        let size = size_before
                            .or_else(|| {
                                track_number
                                    .checked_sub(1)
                                    .and_then(|before| sheet.tracks.get(before))
                                    .map(|before| before.mode.sector_size())
                            })
                            .unwrap_or(track.mode.sector_size());
                        index.frame.checked_mul(size).ok_or_else(overflow)?
                    }
                    Some((frame, offset)) => {
                        let size = size_before.unwrap_or(track.mode.sector_size());
                        index
                            .frame
                            .checked_sub(frame)
                            .and_then(|frames| frames.checked_mul(size))
                            .and_then(|bytes| bytes.checked_add(offset))
                            .ok_or_else(overflow)?
                    }
                };
                if offset > info.data_len {
                    return Err(overflow());
                }
                points.push((track_number, *index, offset));
                previous = Some((index.frame, offset));
                size_before = Some(track.mode.sector_size());
            }
        }
    }
    let mut tracks = Vec::with_capacity(sheet.tracks.len());
    for (track_number, track) in sheet.tracks.iter().enumerate() {
        let start = track
            .start()
            .ok_or_else(|| invalid(n_!("a track of the cue sheet has no INDEX 01")))?;
        let info = files.get(start.file).ok_or_else(overflow)?;
        let begin = points
            .iter()
            .find(|(number, index, _)| *number == track_number && *index == start)
            .map(|(_, _, offset)| *offset)
            .ok_or_else(overflow)?;
        let end = points
            .iter()
            .filter(|(number, index, offset)| {
                index.file == start.file && *number != track_number && *offset > begin
            })
            .map(|(_, _, offset)| *offset)
            .min()
            .unwrap_or(info.data_len);
        let sectors = (end - begin) / track.mode.sector_size();
        tracks.push(Track {
            number: track.number,
            mode: track.mode,
            file: start.file,
            start: info.data_offset.checked_add(begin).ok_or_else(overflow)?,
            sectors,
            swap: info.swap,
            title: track.title.clone(),
            performer: track.performer.clone(),
        });
    }
    Ok(tracks)
}

/// The mode of a raw CD image starting with the data sector `head`: Mode 1 or
/// Mode 2 (read as XA Form 1) by the sync pattern and the header's mode byte.
pub fn raw_mode(head: &[u8]) -> Option<TrackMode> {
    if head.len() < 16 || head[..12] != SYNC {
        return None;
    }
    match head[15] {
        1 => Some(TrackMode::Mode1Raw),
        2 => Some(TrackMode::Mode2Raw),
        _ => None,
    }
}

/// The single data track of a raw CD image of `len` bytes whose first sector
/// is `head`, if it starts like one and is large enough for a volume descriptor.
pub fn raw_track(head: &[u8], len: u64) -> Option<Track> {
    let mode = raw_mode(head)?;
    let sectors = len / RAW_SECTOR;
    (sectors > iso::DESCRIPTOR_START).then_some(Track {
        number: 1,
        mode,
        file: 0,
        start: 0,
        sectors,
        swap: false,
        title: None,
        performer: None,
    })
}

/// Whether the file at `path` is a raw CD image holding an ISO 9660 volume
/// (reads its first sector and a few bytes of its volume descriptors).
pub fn probe_raw_file(path: &Path) -> bool {
    let probe = || -> io::Result<bool> {
        let file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        Ok(probe_raw_reader(file, len))
    };
    probe().unwrap_or(false)
}

/// [`probe_raw_file`] for the file `reader` of `len` bytes, read from its start.
pub fn probe_raw_reader<R: Read + Seek>(mut reader: R, len: u64) -> bool {
    let probe = || -> io::Result<bool> {
        let mut head = [0; 16];
        reader.read_exact(&mut head)?;
        let Some(track) = raw_track(&head, len) else {
            return Ok(false);
        };
        Ok(track.disc_kind(reader)? == Some(DiscKind::Iso9660))
    };
    probe().unwrap_or(false)
}

/// A 44-byte WAV header for `pcm_len` bytes of CD audio (16-bit stereo PCM at
/// 44.1 kHz). Sizes beyond 4 GiB (impossible on a CD) are capped.
pub fn wav_header(pcm_len: u64) -> [u8; 44] {
    let data = u32::try_from(pcm_len).unwrap_or(u32::MAX - 36);
    let riff = data.saturating_add(36);
    let mut header = [0; 44];
    header[..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&riff.to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16_u32.to_le_bytes());
    header[20..22].copy_from_slice(&1_u16.to_le_bytes()); // PCM
    header[22..24].copy_from_slice(&2_u16.to_le_bytes()); // stereo
    header[24..28].copy_from_slice(&44_100_u32.to_le_bytes());
    header[28..32].copy_from_slice(&(44_100_u32 * 4).to_le_bytes()); // bytes per second
    header[32..34].copy_from_slice(&4_u16.to_le_bytes()); // block align
    header[34..36].copy_from_slice(&16_u16.to_le_bytes()); // bits per sample
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data.to_le_bytes());
    header
}

/// `Read + Seek` over the payload of the sectors of one track: `payload` bytes
/// at `offset` in each of `count` sectors of `stride` bytes from `start` in
/// `inner`. Reads up to [`CACHE_SECTORS`] sectors at once. A file that ends
/// early fails with `UnexpectedEof`.
pub struct Sectors<R> {
    inner: R,
    start: u64,
    count: u64,
    stride: u64,
    offset: u64,
    payload: u64,
    swap: bool,
    pos: u64,
    /// The raw sectors `cache_first..cache_first + cache_count`.
    cache: Vec<u8>,
    cache_first: u64,
    cache_count: u64,
}

impl<R> Sectors<R> {
    /// The number of payload bytes.
    pub fn len(&self) -> u64 {
        self.count.saturating_mul(self.payload)
    }

    /// Whether there are no sectors.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl<R: Read + Seek> Sectors<R> {
    /// Reads the sectors from `sector` on into the cache.
    fn fill(&mut self, sector: u64) -> io::Result<()> {
        let count = (self.count - sector).min(CACHE_SECTORS);
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad CD image sector");
        let at = sector
            .checked_mul(self.stride)
            .and_then(|bytes| bytes.checked_add(self.start))
            .ok_or_else(bad)?;
        // At most CACHE_SECTORS sectors of at most 2448 bytes.
        let bytes = usize::try_from(count * self.stride).map_err(|_| bad())?;
        self.cache.resize(bytes, 0);
        self.cache_count = 0;
        self.inner.seek(SeekFrom::Start(at))?;
        self.inner.read_exact(&mut self.cache).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated CD image track file",
                )
            } else {
                error
            }
        })?;
        if self.swap {
            for pair in self.cache.as_chunks_mut::<2>().0 {
                pair.swap(0, 1);
            }
        }
        self.cache_first = sector;
        self.cache_count = count;
        Ok(())
    }
}

impl<R: Read + Seek> Read for Sectors<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        while done < buffer.len() && self.pos < self.len() {
            let sector = self.pos / self.payload;
            let within = self.pos % self.payload;
            if !(self.cache_first..self.cache_first + self.cache_count).contains(&sector) {
                if done > 0 {
                    break;
                }
                self.fill(sector)?;
            }
            // Both are below the cache size, a usize.
            let raw =
                usize::try_from((sector - self.cache_first) * self.stride + self.offset + within)
                    .map_err(io::Error::other)?;
            let left = usize::try_from(self.payload - within).map_err(io::Error::other)?;
            let count = left.min(buffer.len() - done);
            let source = self
                .cache
                .get(raw..raw + count)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad CD image sector"))?;
            buffer[done..done + count].copy_from_slice(source);
            done += count;
            self.pos += count as u64;
        }
        Ok(done)
    }
}

impl<R: Read + Seek> Seek for Sectors<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len().checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;
        self.pos = target;
        Ok(target)
    }
}

#[cfg(test)]
mod tests;
