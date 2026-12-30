//! Summaries of disc and disk images for previews (the quick view and the
//! viewer's metadata mode): what the image is, its volume, partitions or
//! tracks and the first entries of its root, read from the headers and tables
//! only. Built on the readers of the archive formats (nothing is parsed here
//! a second time), bounded like them, and never listing a whole file system:
//! the root of a disc or of a bare FAT volume stops at its first nested entry,
//! the partitions of a disk are not opened.
//!
//! [`summarize`] detects the image with the archive formats' own detection
//! and returns `None` for anything else. Texts marked with `n_!` are English
//! and translated by the caller; failure reasons are translated already.
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::i18n::{Fill, gettext};
use crate::vfs::CancelToken;

use super::cue::{self, CueSheet, Track, sheet};
use super::cue_format::{open_files, read_sheet};
use super::fat::{self, FatError, FatVolume, Region};
use super::iso::{self, DiscKind, IsoError, IsoSummary, RootEntry};
use super::vdisk::volume_manager::Group;
use super::vdisk::{
    self, ContainerInfo, ContainerKind, DiskError, DiskImage, FILE_SYSTEMS, FsDriver, Scheme,
    Siblings, Volume, VolumeDiagnosis, image_facts,
};
use super::{HEAD_BYTES, PROBE_BYTES, Probe, builtin_formats};

/// What a summary is built from.
#[derive(Clone, Copy)]
pub struct SummaryInput<'a> {
    /// The file name of the image.
    pub name: &'a str,
    /// The local path of the image, for the files next to it (the track
    /// files of a CUE sheet, the extents of a VMDK image).
    pub path: Option<&'a Path>,
    pub cancel: &'a CancelToken,
    /// How many entries of the root folder are listed.
    pub max_contents: usize,
}

/// The summary of a disc image or a disk image.
#[derive(Clone, Debug, PartialEq)]
pub enum ImageSummary {
    Disc(DiscSummary),
    Disk(DiskSummary),
}

/// A CD or DVD image.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscSummary {
    /// The format ("ISO disc image"; marked for translation).
    pub format: Cow<'static, str>,
    /// The UDF structure standard of a UDF image ("NSR02", "NSR03").
    pub udf: Option<&'static str>,
    /// The ISO 9660 volume (of the first data track of a CD image).
    pub iso: Option<IsoSummary>,
    /// The disc title and performer of a CUE sheet.
    pub title: Option<String>,
    pub performer: Option<String>,
    pub tracks: Vec<TrackSummary>,
    /// Why the image cannot be opened (translated).
    pub failure: Option<String>,
}

/// One track of a CD image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackSummary {
    pub number: u8,
    pub audio: bool,
    /// The mode as a CUE sheet writes it (`AUDIO`, `MODE1/2352`).
    pub mode: &'static str,
    /// The length, when the track file is known.
    pub length: Option<Duration>,
    pub file: Option<String>,
    pub title: Option<String>,
    pub performer: Option<String>,
}

/// A virtual or physical disk image: a container with a partition table, a
/// bare volume or a floppy.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskSummary {
    /// The format ("QCOW2 disk image"; marked for translation).
    pub format: Cow<'static, str>,
    pub container: ContainerInfo,
    /// The size of the disk as the guest sees it.
    pub virtual_size: Option<u64>,
    pub scheme: Option<Scheme>,
    /// The GUID of a GPT disk.
    pub guid: Option<String>,
    /// The partitions, or the one volume of a disk without a table.
    pub volumes: Vec<VolumeSummary>,
    /// The first entries of the root of a bare volume (listed for FAT).
    pub contents: Vec<RootEntry>,
    pub contents_total: usize,
    /// Why the image cannot be opened (translated).
    pub failure: Option<String>,
    /// The details of `failure`: what the container says and what blocks it.
    pub diagnosis: Option<Arc<VolumeDiagnosis>>,
    /// The parent images of a differencing image, the nearest first.
    pub chain: Vec<vdisk::ChainEntry>,
}

/// A partition, or the whole disk when it has no partition table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeSummary {
    /// The partition number (`None` for the whole disk).
    pub number: Option<u32>,
    pub name: Option<String>,
    /// The partition type (translated).
    pub type_text: Option<String>,
    /// The file system (translated; `Unknown` when not recognised).
    pub file_system: String,
    pub label: Option<String>,
    pub size: u64,
    /// The bytes in use and the bytes of the file system, when its header
    /// says.
    pub used: Option<(u64, u64)>,
    /// Why the volume cannot be browsed (translated).
    pub unreadable: Option<String>,
    /// The details of `unreadable`: the file system, its fields and the
    /// features or damage that block it.
    pub diagnosis: Option<Arc<VolumeDiagnosis>>,
    /// What the header of an encrypted volume says (version, cipher, key
    /// protectors), read without unlocking it.
    pub encryption: Vec<vdisk::Fact>,
    /// What the file system reader says about a readable volume (translated):
    /// a Btrfs log tree replayed or ignored. For a volume group, what is said
    /// about its logical volumes, each note behind the volume's name.
    pub notes: Vec<String>,
}

/// Probes `reader` (`size` bytes) with the archive formats and summarizes it
/// when it is a disc or disk image. `None` for everything else.
///
/// # Errors
///
/// Reading the probe bytes failed.
pub fn summarize<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    input: &SummaryInput<'_>,
) -> io::Result<Option<ImageSummary>> {
    let lowercase = input.name.to_ascii_lowercase();
    let mut head = [0; HEAD_BYTES];
    reader.seek(SeekFrom::Start(0))?;
    let filled = fill(reader, &mut head)?;
    let mut tail = [0; vdisk::TAIL_BYTES];
    let mut tail_filled = 0;
    if size >= tail.len() as u64 {
        reader.seek(SeekFrom::Start(size - tail.len() as u64))?;
        tail_filled = fill(reader, &mut tail)?;
    }
    let mut deep = [0; vdisk::DEEP_BYTES];
    let mut deep_filled = 0;
    if size >= vdisk::DEEP_AT + deep.len() as u64 {
        reader.seek(SeekFrom::Start(vdisk::DEEP_AT))?;
        deep_filled = fill(reader, &mut deep)?;
    }
    let descriptors = iso::descriptor_ids(reader, size)?;
    let disc = iso::disc_kind(reader, size, &descriptors)?;
    let probe = Probe {
        name: &lowercase,
        magic: &head[..filled.min(PROBE_BYTES)],
        size,
        disk_size: input
            .path
            .map_or(size, |path| vdisk::split::probe_len(path, size)),
        descriptors: &descriptors,
        disc,
        head: &head[..filled],
        tail: &tail[..tail_filled],
        deep: &deep[..deep_filled],
        // Summaries are of disc and disk images: no programs, no volumes,
        // no messages or mailboxes.
        sfx: None,
        volumes: None,
        message: false,
        mailbox: false,
    };
    let Some(format) = builtin_formats()
        .iter()
        .find(|format| format.detect(&probe))
    else {
        return Ok(None);
    };
    let kind = format.kind();
    let label = format.label();
    reader.seek(SeekFrom::Start(0))?;
    let summary = match kind.as_str() {
        "archive/iso" => disc_iso(reader, size, label, input),
        "archive/udf" => {
            let udf = descriptors.iter().find_map(|id| match &id[1..] {
                b"NSR02" => Some("NSR02"),
                b"NSR03" => Some("NSR03"),
                _ => None,
            });
            // A UDF bridge whose ISO 9660 tree is a stub: what its volume
            // descriptors say (label, boot record), not the stub's files.
            let iso = (iso::classify(&descriptors) == Some(DiscKind::Iso9660))
                .then(|| iso::summarize(reader, size, input.cancel, 0).ok())
                .flatten()
                .map(|iso| IsoSummary {
                    root: Vec::new(),
                    root_total: 0,
                    ..iso
                });
            ImageSummary::Disc(DiscSummary {
                udf,
                iso,
                ..empty_disc(label)
            })
        }
        "archive/cue" => cue_sheet(reader, size, label, input),
        "archive/bin" => cue_raw(reader, size, &head[..filled], label, input),
        "archive/fat" => fat_image(reader, size, label, input),
        // One volume without a partition table, as a raw disk image of it.
        "archive/squashfs" => disk_image(reader, size, ContainerKind::RAW, label, input),
        other => {
            let Some(container) = vdisk::CONTAINERS
                .iter()
                .copied()
                .find(|container| container.kind() == other)
            else {
                return Ok(None);
            };
            disk_image(reader, size, container, label, input)
        }
    };
    Ok(Some(summary))
}

fn fill<R: Read + ?Sized>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn empty_disc(format: Cow<'static, str>) -> DiscSummary {
    DiscSummary {
        format,
        udf: None,
        iso: None,
        title: None,
        performer: None,
        tracks: Vec::new(),
        failure: None,
    }
}

fn empty_disk(format: Cow<'static, str>) -> DiskSummary {
    DiskSummary {
        format,
        container: ContainerInfo::default(),
        virtual_size: None,
        scheme: None,
        guid: None,
        volumes: Vec::new(),
        contents: Vec::new(),
        contents_total: 0,
        failure: None,
        diagnosis: None,
        chain: Vec::new(),
    }
}

fn iso_failure(error: &IsoError) -> String {
    match error {
        IsoError::Invalid(reason) => gettext(reason),
        other => other.to_string(),
    }
}

fn disc_iso<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
    format: Cow<'static, str>,
    input: &SummaryInput<'_>,
) -> ImageSummary {
    let mut summary = empty_disc(format);
    match iso::summarize(reader, size, input.cancel, input.max_contents) {
        Ok(iso) => summary.iso = Some(iso),
        Err(error) => summary.failure = Some(iso_failure(&error)),
    }
    ImageSummary::Disc(summary)
}

fn track_summary(track: &Track, file: Option<String>) -> TrackSummary {
    TrackSummary {
        number: track.number,
        audio: track.mode.is_audio(),
        mode: track.mode.name(),
        length: Some(length_of(track.sectors)),
        file,
        title: track.title.clone(),
        performer: track.performer.clone(),
    }
}

fn length_of(sectors: u64) -> Duration {
    // A sector is 1/75 s.
    Duration::from_millis(sectors.saturating_mul(1000) / sheet::FRAMES_PER_SECOND)
}

/// The ISO 9660 volume of a data `track` read through `file`.
fn track_volume<R: Read + Seek>(
    track: &Track,
    file: R,
    input: &SummaryInput<'_>,
) -> Result<Option<IsoSummary>, String> {
    let mut reader = track.reader(file);
    let ids = iso::descriptor_ids(&mut reader, track.data_len()).map_err(|e| e.to_string())?;
    if iso::classify(&ids) != Some(DiscKind::Iso9660) {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let len = track.data_len();
    iso::summarize(&mut reader, len, input.cancel, input.max_contents)
        .map(Some)
        .map_err(|error| iso_failure(&error))
}

fn cue_sheet<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    format: Cow<'static, str>,
    input: &SummaryInput<'_>,
) -> ImageSummary {
    let mut summary = empty_disc(format);
    let source: &mut R = reader;
    let sheet = match read_sheet(&mut *source, size) {
        Ok(sheet) => sheet,
        Err(error) => {
            summary.failure = Some(cue_failure(&error));
            return ImageSummary::Disc(summary);
        }
    };
    summary.title.clone_from(&sheet.title);
    summary.performer.clone_from(&sheet.performer);
    let Some(path) = input.path else {
        summary.tracks = sheet_tracks(&sheet);
        summary.failure = Some(gettext(
            "the track files of a cue sheet cannot be read from here",
        ));
        return ImageSummary::Disc(summary);
    };
    let laid_out = open_files(&sheet, path)
        .and_then(|(files, infos)| cue::layout(&sheet, &infos).map(|tracks| (files, tracks)));
    let (files, tracks) = match laid_out {
        Ok(found) => found,
        Err(error) => {
            summary.tracks = sheet_tracks(&sheet);
            summary.failure = Some(cue_failure(&error));
            return ImageSummary::Disc(summary);
        }
    };
    summary.tracks = tracks
        .iter()
        .map(|track| track_summary(track, files.get(track.file).map(|file| file.name.clone())))
        .collect();
    let data = tracks.iter().find(|track| !track.mode.is_audio());
    if let (Some(track), Some(siblings)) = (data, Siblings::of(path))
        && let Some(file) = files.get(track.file)
        && let Ok(handle) = siblings.open(&file.name)
    {
        match track_volume(track, handle, input) {
            Ok(volume) => summary.iso = volume,
            Err(reason) => summary.failure = Some(reason),
        }
    }
    ImageSummary::Disc(summary)
}

/// The tracks of a sheet whose track files are not available (no lengths).
fn sheet_tracks(sheet: &CueSheet) -> Vec<TrackSummary> {
    sheet
        .tracks
        .iter()
        .map(|track| TrackSummary {
            number: track.number,
            audio: track.mode.is_audio(),
            mode: track.mode.name(),
            length: None,
            file: sheet
                .files
                .get(track.start().map_or(0, |index| index.file))
                .map(|file| file.name.clone()),
            title: track.title.clone(),
            performer: track.performer.clone(),
        })
        .collect()
}

fn cue_failure(error: &cue::CueError) -> String {
    match error {
        cue::CueError::Invalid(reason) => gettext(reason),
        other @ cue::CueError::Io(_) => other.to_string(),
    }
}

fn cue_raw<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    head: &[u8],
    format: Cow<'static, str>,
    input: &SummaryInput<'_>,
) -> ImageSummary {
    let mut summary = empty_disc(format);
    let Some(track) = cue::raw_track(head, size) else {
        return ImageSummary::Disc(summary);
    };
    summary.tracks = vec![track_summary(&track, None)];
    match track_volume(&track, reader, input) {
        Ok(volume) => summary.iso = volume,
        Err(reason) => summary.failure = Some(reason),
    }
    ImageSummary::Disc(summary)
}

fn disk_failure(error: &DiskError) -> Option<String> {
    match error {
        DiskError::Cancelled => None,
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => Some(gettext(reason)),
        DiskError::Refused(refusal) => Some(refusal.message.clone()),
        DiskError::Io(error) => Some(error.to_string()),
    }
}

/// Stops listing a FAT root at its first nested entry.
enum Stop {
    /// The scan itself failed (the listing keeps what it has).
    Failed,
    Done,
}

impl From<FatError> for Stop {
    fn from(_: FatError) -> Self {
        Self::Failed
    }
}

/// The first entries of the root folder of the FAT volume in `region`. FAT
/// scans read the root folder whole before any folder below it.
fn fat_root<R: Read + Seek + ?Sized>(
    reader: &mut R,
    region: Region,
    floppy_name: bool,
    input: &SummaryInput<'_>,
) -> (Vec<RootEntry>, usize) {
    let Ok(volume) = FatVolume::open(reader, region, floppy_name) else {
        return (Vec::new(), 0);
    };
    let mut root = Vec::new();
    let limits = fat::Limits {
        max_records: 20_000,
        ..fat::Limits::default()
    };
    let _ = volume.scan(reader, limits, input.cancel, &mut |entry| {
        if entry.path.contains('/') {
            return Err(Stop::Done);
        }
        root.push(RootEntry {
            is_dir: entry.is_dir,
            name: entry.path,
            size: entry.size,
        });
        Ok(())
    });
    sort_root(&mut root);
    let total = root.len();
    root.truncate(input.max_contents);
    (root, total)
}

fn sort_root(root: &mut [RootEntry]) {
    root.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

fn fat_image<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    format: Cow<'static, str>,
    input: &SummaryInput<'_>,
) -> ImageSummary {
    let mut summary = empty_disk(format);
    summary.virtual_size = Some(size);
    let region = Region::whole(size);
    let floppy_name = fat::has_floppy_suffix(&input.name.to_ascii_lowercase());
    let facts = fat_facts(reader, region, floppy_name);
    summary.volumes.push(VolumeSummary {
        number: None,
        name: None,
        type_text: None,
        file_system: facts.name.unwrap_or_else(|| gettext("FAT")),
        label: facts.label,
        size,
        used: facts.used,
        unreadable: None,
        diagnosis: None,
        encryption: Vec::new(),
        notes: Vec::new(),
    });
    let (root, total) = fat_root(reader, region, floppy_name, input);
    summary.contents = root;
    summary.contents_total = total;
    ImageSummary::Disk(summary)
}

/// What a volume's header says besides its file system.
#[derive(Default)]
struct Facts {
    name: Option<String>,
    label: Option<String>,
    used: Option<(u64, u64)>,
}

fn read_exact_at<R: Read + Seek + ?Sized>(reader: &mut R, at: u64, buffer: &mut [u8]) -> bool {
    reader.seek(SeekFrom::Start(at)).is_ok() && reader.read_exact(buffer).is_ok()
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(raw)
}

fn text_field(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text: String = String::from_utf8_lossy(&bytes[..end])
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The label and used space of the FAT volume in `region`: the label of its
/// boot sector, and for FAT32 the free cluster count of its `FSInfo` sector.
fn fat_facts<R: Read + Seek + ?Sized>(reader: &mut R, region: Region, floppy: bool) -> Facts {
    let mut facts = Facts::default();
    let len = usize::try_from(region.len.min(fat::HEAD_BYTES as u64)).unwrap_or(0);
    let mut head = vec![0; len];
    if !read_exact_at(reader, region.offset, &mut head) {
        return facts;
    }
    let Some(geometry) = fat::probe(&head, region.len, floppy) else {
        return facts;
    };
    facts.name = Some(
        match geometry.fat_type {
            fat::FatType::Fat12 => "FAT12",
            fat::FatType::Fat16 => "FAT16",
            fat::FatType::Fat32 => "FAT32",
        }
        .to_owned(),
    );
    facts.label.clone_from(&geometry.boot_label);
    if geometry.fat_type == fat::FatType::Fat32 && head.len() >= 50 {
        let info = u64::from(le16(&head, 48)) * u64::from(geometry.bytes_per_sector);
        let mut sector = [0; 512];
        if info > 0
            && info + 512 <= region.len
            && read_exact_at(reader, region.offset + info, &mut sector)
            && le32(&sector, 0) == 0x4161_5252
            && le32(&sector, 484) == 0x6141_7272
        {
            let free = le32(&sector, 488);
            if free <= geometry.clusters {
                let total = geometry.data_bytes();
                let free = u64::from(free) * geometry.cluster_bytes;
                facts.used = Some((total.saturating_sub(free), total));
            }
        }
    }
    facts
}

/// The label and used space of an ext, Btrfs or XFS volume, from its
/// superblock.
fn superblock_facts<R: Read + Seek + ?Sized>(reader: &mut R, region: Region, id: &str) -> Facts {
    let mut facts = Facts::default();
    match id {
        "ext" => {
            let mut block = [0; 1024];
            if region.len < 2048 || !read_exact_at(reader, region.offset + 1024, &mut block) {
                return facts;
            }
            facts.label = text_field(&block[0x78..0x88]);
            let shift = le32(&block, 0x18);
            if shift > 6 {
                return facts;
            }
            let unit = 1024_u64 << shift;
            let wide = le32(&block, 0x60) & 0x80 != 0 && le16(&block, 0xFE) >= 64;
            let high = |at: usize| {
                if wide {
                    u64::from(le32(&block, at)) << 32
                } else {
                    0
                }
            };
            let total = (u64::from(le32(&block, 0x4)) | high(0x150)).saturating_mul(unit);
            let free = (u64::from(le32(&block, 0xC)) | high(0x158)).saturating_mul(unit);
            if total > 0 && free <= total {
                facts.used = Some((total - free, total));
            }
        }
        "btrfs" => {
            let mut block = [0; 0x230];
            if !read_exact_at(reader, region.offset + 0x1_0000, &mut block) {
                return facts;
            }
            facts.label = text_field(&block[0x12B..0x22B]);
            let total = le64(&block, 0x70);
            let used = le64(&block, 0x78);
            if total > 0 && used <= total {
                facts.used = Some((used, total));
            }
        }
        "xfs" => {
            let mut block = [0; 0x98];
            if !read_exact_at(reader, region.offset, &mut block) {
                return facts;
            }
            facts.label = text_field(&block[0x6C..0x78]);
            let unit = u64::from(vdisk::be32(&block, 0x4));
            // The log is no space of files (as `df` counts).
            let total = vdisk::be64(&block, 0x8)
                .saturating_sub(u64::from(vdisk::be32(&block, 0x60)))
                .saturating_mul(unit);
            let free = vdisk::be64(&block, 0x90).saturating_mul(unit);
            if total > 0 && free <= total {
                facts.used = Some((total - free, total));
            }
        }
        _ => {}
    }
    facts
}

fn volume_summary<R: Read + Seek + ?Sized>(disk: &mut R, volume: &Volume) -> VolumeSummary {
    let facts = match volume.file_system.driver().map(FsDriver::id) {
        Some("fat") => fat_facts(&mut *disk, volume.region, false),
        Some(id @ ("ext" | "btrfs" | "xfs")) => superblock_facts(&mut *disk, volume.region, id),
        _ => Facts::default(),
    };
    let partition = volume.partition.as_ref();
    let diagnosis = refusal_of(disk, volume);
    let notes = if diagnosis.is_none() {
        volume_notes(disk, volume)
    } else {
        Vec::new()
    };
    VolumeSummary {
        number: partition.map(|partition| partition.number),
        name: partition.and_then(|partition| partition.name.clone()),
        type_text: volume.type_text(),
        file_system: volume.file_system_text(),
        label: facts.label,
        size: volume.region.len,
        used: facts.used,
        unreadable: volume.unreadable.clone(),
        diagnosis,
        encryption: vdisk::encryption_facts(disk, volume),
        notes,
    }
}

/// What the file system reader says about the readable volume `volume`.
fn volume_notes<R: Read + Seek + ?Sized>(disk: &mut R, volume: &Volume) -> Vec<String> {
    volume.driver().map_or_else(Vec::new, |driver| {
        driver.notes(&mut volume.reader(&mut *disk), volume.region.len)
    })
}

/// The notes about the readable logical volumes of `group`, each with the
/// name of its volume. At most `left` volumes are read, and counted off.
fn group_notes<R: Read + Seek + ?Sized>(
    disk: &mut R,
    group: &Group,
    left: &mut usize,
    cancel: &CancelToken,
) -> Vec<String> {
    let mut notes = Vec::new();
    for volume in &group.volumes {
        if *left == 0 || cancel.is_cancelled() {
            break;
        }
        *left -= 1;
        if refusal_of(disk, volume).is_some() {
            continue;
        }
        let name = volume
            .logical
            .as_ref()
            .map_or(volume.folder.as_str(), |facts| facts.name.as_str());
        notes.extend(
            volume_notes(disk, volume).into_iter().map(|note| {
                gettext("{name}: {message}").fill(&[("name", &name), ("message", &note)])
            }),
        );
    }
    notes
}

/// Why the volume cannot be browsed, when it cannot: refused by its file
/// system, or by the driver that checks its superblock.
fn refusal_of<R: Read + Seek + ?Sized>(
    disk: &mut R,
    volume: &Volume,
) -> Option<Arc<VolumeDiagnosis>> {
    if volume.unreadable.is_some() {
        return Some(Arc::new(vdisk::diagnose(disk, volume, None)));
    }
    let driver = volume.driver().filter(|driver| driver.id() != "fat")?;
    let error = {
        let mut reader = volume.reader(&mut *disk);
        driver.check(&mut reader, volume.region.len).err()?
    };
    if matches!(error, DiskError::Cancelled) {
        return None;
    }
    Some(Arc::new(vdisk::diagnose(disk, volume, Some(&error))))
}

/// The most partitions whose headers are read for labels and free space, and
/// the most logical volumes whose headers are read for notes.
const MAX_FACT_VOLUMES: usize = 32;

fn disk_image<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    container: ContainerKind,
    format: Cow<'static, str>,
    input: &SummaryInput<'_>,
) -> ImageSummary {
    let mut summary = empty_disk(format);
    let siblings = input.path.and_then(Siblings::of);
    // An encrypted image is never unlocked here (no password is asked for):
    // its header facts only.
    let opened = vdisk::open_disk_with(&mut *reader, size, container, siblings.as_ref());
    if let Ok(disk) = &opened
        && disk.lock().is_some()
    {
        summary.virtual_size = Some(disk.size);
        summary.container = vdisk::container_info(container, reader, size);
        if let Some(note) = disk.lock().and_then(|lock| lock.note())
            && !summary.container.notes.contains(&note)
        {
            summary.container.notes.push(note);
        }
        return ImageSummary::Disk(summary);
    }
    // A differencing image reads through its parents (never unlocked here:
    // with a locked parent, the chain and the header facts only).
    let opened = opened.and_then(|disk| {
        let chain = vdisk::parent::resolve(&disk, input.path, vdisk::CONTAINERS, input.cancel)?;
        summary.chain = chain.iter().map(vdisk::parent::Resolved::entry).collect();
        let locked = chain.iter().any(|parent| parent.disk.lock().is_some());
        Ok((vdisk::parent::assemble(disk, chain), locked))
    });
    if let Ok((disk, true)) = &opened {
        summary.virtual_size = Some(disk.size);
        summary.container = vdisk::container_info(container, reader, size);
        return ImageSummary::Disk(summary);
    }
    let opened = opened
        .and_then(|(disk, _)| DiskImage::from_disk(&mut *reader, container, disk, FILE_SYSTEMS));
    let (image, mut disk) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            summary.failure = disk_failure(&error);
            if !matches!(error, DiskError::Cancelled) {
                let image = image_facts(container, reader, size);
                summary.diagnosis = Some(Arc::new(vdisk::diagnose_image(image, &error)));
            }
            summary.container = vdisk::container_info(container, reader, size);
            return ImageSummary::Disk(summary);
        }
    };
    summary.virtual_size = Some(image.disk.size);
    summary.scheme = image.scheme;
    if image.scheme == Some(Scheme::Gpt) {
        let mut header = [0; 92];
        if read_exact_at(&mut disk, 512, &mut header) && &header[..8] == b"EFI PART" {
            let mut guid = [0; 16];
            guid.copy_from_slice(&header[56..72]);
            summary.guid = Some(vdisk::partition::guid_text(&guid));
        }
    }
    // A group is listed under its first member only.
    let mut groups: Vec<&Arc<Group>> = Vec::new();
    let mut logical_left = MAX_FACT_VOLUMES;
    for (index, volume) in image.volumes.iter().enumerate() {
        if input.cancel.is_cancelled() {
            break;
        }
        summary.volumes.push(if index < MAX_FACT_VOLUMES {
            let mut facts = volume_summary(&mut disk, volume);
            if let Some(group) = &volume.group
                && !groups.iter().any(|known| Arc::ptr_eq(known, group))
            {
                groups.push(group);
                let notes = group_notes(&mut disk, group, &mut logical_left, input.cancel);
                facts.notes.extend(notes);
            }
            facts
        } else {
            VolumeSummary {
                number: volume.partition.as_ref().map(|partition| partition.number),
                name: volume.partition.as_ref().and_then(|p| p.name.clone()),
                type_text: volume.type_text(),
                file_system: volume.file_system_text(),
                label: None,
                size: volume.region.len,
                used: None,
                unreadable: volume.unreadable.clone(),
                diagnosis: None,
                encryption: Vec::new(),
                notes: Vec::new(),
            }
        });
    }
    // A bare FAT volume (a disk without a partition table) lists its root.
    if image.scheme.is_none()
        && let [volume] = image.volumes.as_slice()
        && volume.file_system.driver().map(FsDriver::id) == Some("fat")
    {
        let (root, total) = fat_root(&mut disk, volume.region, false, input);
        summary.contents = root;
        summary.contents_total = total;
    }
    drop(disk);
    summary.container = vdisk::container_info(container, reader, size);
    ImageSummary::Disk(summary)
}
