//! Audio properties and tags via `lofty` (MP3, FLAC, Ogg Vorbis/Opus/Speex,
//! MPEG-4 audio, AAC, WAV, AIFF, APE, `WavPack`, Musepack, DSD).
//!
//! Cover art is never read, and lofty caps its own allocations (16 MiB by
//! default); the read budget bounds the I/O.

use std::io::{BufReader, Read, Seek, SeekFrom};

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};

use crate::i18n::gettext;
use crate::n_;

use super::{Budget, Metadata, MetadataGroup, MetadataKind, MetadataValue};

pub(super) fn extract(source: &mut Budget<'_>, header: &[u8], extension: &str) -> Option<Metadata> {
    let tagged = read_tagged(source, extension, None);
    let mut metadata = Metadata {
        kind: MetadataKind::Audio,
        groups: Vec::new(),
    };
    let Some(tagged) = tagged else {
        let name = fallback_format(header, extension)?;
        let mut audio = MetadataGroup::new(n_!("Audio"));
        audio.push(
            "audio.format",
            n_!("Format"),
            MetadataValue::Text(name.to_owned()),
        );
        metadata.push_group(audio);
        return Some(metadata);
    };
    let mut audio = MetadataGroup::new(n_!("Audio"));
    audio.push(
        "audio.format",
        n_!("Format"),
        MetadataValue::Text(gettext(format_name(tagged.file_type(), header, extension))),
    );
    push_properties(&tagged, &mut audio);
    metadata.push_group(audio);
    if let Some(tags) = tags_group(&tagged) {
        metadata.push_group(tags);
    }
    Some(metadata)
}

/// Parses the file with lofty. `file_type` forces a type (MP4 video);
/// otherwise lofty probes the content, then the extension.
pub(super) fn read_tagged(
    source: &mut Budget<'_>,
    extension: &str,
    file_type: Option<FileType>,
) -> Option<TaggedFile> {
    source.seek(SeekFrom::Start(0)).ok()?;
    let reader = BufReader::new(&mut *source);
    let options = ParseOptions::new()
        .read_cover_art(false)
        .parsing_mode(ParsingMode::BestAttempt);
    let probe = if let Some(file_type) = file_type {
        Probe::with_file_type(reader, file_type)
    } else {
        let probe = Probe::new(reader).guess_file_type().ok()?;
        if probe.file_type().is_some() {
            probe
        } else {
            let file_type = FileType::from_ext(extension)?;
            probe.set_file_type(file_type)
        }
    };
    let mut probe = probe.options(options);
    if probe.file_type() == Some(FileType::Mp4) {
        // Past the buffer: it would read far more than the box headers.
        let source = probe.into_inner().into_inner();
        if !boxes_fit(source) {
            return None;
        }
        source.seek(SeekFrom::Start(0)).ok()?;
        probe = Probe::with_file_type(BufReader::new(source), FileType::Mp4).options(options);
    }
    probe.read().ok()
}

/// The most boxes [`boxes_fit`] looks at, before `moov` and inside it.
const MAX_MOOV_BOXES: usize = 10_000;

/// Whether the boxes `lofty` reads inside `moov` stay within the box they are
/// in. `lofty` 0.26 bounds its reads to `moov` loosely: after a box that
/// claims more, or one of size 0 or with a 64-bit size there, it can read a
/// header across the end and subtract past zero.
fn boxes_fit(reader: &mut (impl Read + Seek)) -> bool {
    let Ok(end) = reader.seek(SeekFrom::End(0)) else {
        return false;
    };
    // The first `moov`, the one `lofty` reads. What comes before it is not
    // held to these rules.
    let (mut at, mut left) = (0, MAX_MOOV_BOXES);
    while left > 0
        && let Some((size, kind)) = box_header(reader, at, end)
    {
        left -= 1;
        let (size, header) = match size {
            0 => (end - at, 8),
            1 => {
                let mut large = [0; 8];
                if reader.read_exact(&mut large).is_err() {
                    return true;
                }
                (u64::from_be_bytes(large), 16)
            }
            size => (size, 8),
        };
        if size < header {
            return true;
        }
        let next = at.saturating_add(size);
        if &kind == b"moov" {
            return children_fit(reader, at + header, next.min(end), *b"moov", &mut left);
        }
        at = next;
    }
    true
}

/// [`boxes_fit`] for the boxes from `at` to `end`, those of a `parent` box.
/// Only the boxes `lofty` looks into are descended into.
fn children_fit(
    reader: &mut (impl Read + Seek),
    mut at: u64,
    end: u64,
    parent: [u8; 4],
    left: &mut usize,
) -> bool {
    while let Some((size, kind)) = box_header(reader, at, end) {
        // `lofty` stops at a name like this, whatever the size.
        if !kind
            .iter()
            .all(|byte| (b' '..=b'~').contains(byte) || *byte == 0xA9)
        {
            return true;
        }
        // It refuses 2 to 7 itself.
        if (2..8).contains(&size) {
            return true;
        }
        if size < 8 || size > end - at || *left == 0 {
            return false;
        }
        *left -= 1;
        let inside = matches!(
            (&parent, &kind),
            (b"moov", b"trak" | b"udta") | (b"udta", b"meta") | (b"meta", b"ilst") | (b"ilst", _)
        );
        if inside {
            // `meta` usually has a version before its boxes.
            let mut skipped = 8;
            if &kind == b"meta" && size >= 16 {
                let mut name = [0; 4];
                let plain = reader.seek(SeekFrom::Start(at + 12)).is_ok()
                    && reader.read_exact(&mut name).is_ok()
                    && matches!(&name, b"hdlr" | b"ilst" | b"mhdr" | b"ctry" | b"lang");
                skipped = if plain { 8 } else { 12 };
            }
            // Nothing is looked into below an item of `ilst`, whatever its name:
            // boxes named like the ones above could nest without end.
            let name = if &parent == b"ilst" { *b"item" } else { kind };
            if skipped <= size && !children_fit(reader, at + skipped, at + size, name, left) {
                return false;
            }
        }
        at += size;
    }
    true
}

/// The size field and name of the box at `at`, when a header fits before
/// `end`; the reader is left after them.
fn box_header(reader: &mut (impl Read + Seek), at: u64, end: u64) -> Option<(u64, [u8; 4])> {
    if end.saturating_sub(at) < 8 {
        return None;
    }
    reader.seek(SeekFrom::Start(at)).ok()?;
    let mut header = [0; 8];
    reader.read_exact(&mut header).ok()?;
    let (size, kind) = header.split_first_chunk::<4>()?;
    Some((u64::from(u32::from_be_bytes(*size)), kind.try_into().ok()?))
}

fn format_name(file_type: FileType, header: &[u8], extension: &str) -> &'static str {
    match file_type {
        FileType::Aac => "AAC",
        FileType::Aiff => "AIFF",
        FileType::Ape => "Monkey's Audio",
        FileType::Dff => "DSDIFF",
        FileType::Dsf => "DSF",
        FileType::Flac => "FLAC",
        FileType::Mpeg => match extension {
            "mp2" => "MP2",
            "mp1" => "MP1",
            _ => "MP3",
        },
        FileType::Mp4 => "MPEG-4 audio",
        FileType::Mpc => "Musepack",
        FileType::Opus => "Ogg Opus",
        FileType::Vorbis => "Ogg Vorbis",
        FileType::Speex => "Ogg Speex",
        FileType::Wav => "WAV",
        FileType::WavPack => "WavPack",
        _ => fallback_format(header, extension).unwrap_or(n_!("Audio")),
    }
}

/// The format named by the magic bytes, when lofty could not parse the file.
fn fallback_format(header: &[u8], extension: &str) -> Option<&'static str> {
    let starts = |magic: &[u8]| header.starts_with(magic);
    Some(if starts(b"fLaC") {
        "FLAC"
    } else if starts(b"OggS") {
        "Ogg"
    } else if starts(b"RIFF") {
        "WAV"
    } else if starts(b"FORM") {
        "AIFF"
    } else if starts(b"MAC ") {
        "Monkey's Audio"
    } else if starts(b"wvpk") {
        "WavPack"
    } else if starts(b"MPCK") {
        "Musepack"
    } else if starts(b"DSD ") {
        "DSF"
    } else if starts(b"ID3") || starts(&[0xFF]) {
        match extension {
            "aac" => "AAC",
            "flac" => "FLAC",
            _ => "MP3",
        }
    } else if header.get(4..8) == Some(b"ftyp") {
        "MPEG-4 audio"
    } else {
        return None;
    })
}

/// Duration, bitrate, sample rate, channels and bit depth.
pub(super) fn push_properties(tagged: &TaggedFile, audio: &mut MetadataGroup) {
    let properties = tagged.properties();
    let duration = properties.duration();
    if !duration.is_zero() {
        audio.push(
            "audio.duration",
            n_!("Duration"),
            MetadataValue::Duration(duration),
        );
    }
    if let Some(kbps) = properties
        .audio_bitrate()
        .or_else(|| properties.overall_bitrate())
        .filter(|kbps| *kbps > 0)
    {
        audio.push(
            "audio.bitrate",
            n_!("Bitrate"),
            MetadataValue::Bitrate(u64::from(kbps) * 1000),
        );
    }
    if let Some(rate) = properties.sample_rate().filter(|rate| *rate > 0) {
        audio.push(
            "audio.sample_rate",
            n_!("Sample rate"),
            MetadataValue::SampleRate(rate),
        );
    }
    if let Some(channels) = properties.channels().filter(|channels| *channels > 0) {
        audio.push(
            "audio.channels",
            n_!("Channels"),
            MetadataValue::Channels(channels.into()),
        );
    }
    if let Some(depth) = properties.bit_depth().filter(|depth| *depth > 0) {
        audio.push(
            "audio.bit_depth",
            n_!("Bit depth"),
            MetadataValue::Integer(depth.into()),
        );
    }
}

fn number_of(number: Option<u32>, total: Option<u32>) -> Option<MetadataValue> {
    Some(MetadataValue::NumberOf {
        number: number.filter(|n| *n > 0)?,
        total: total.filter(|n| *n > 0),
    })
}

fn text(tag: &Tag, key: ItemKey) -> Option<&str> {
    tag.get_string(key).filter(|value| !value.trim().is_empty())
}

/// Title, artist, album, album artist, date, track, disc, genre and comment
/// from the primary tag (or the first one).
pub(super) fn tags_group(tagged: &TaggedFile) -> Option<MetadataGroup> {
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let mut tags = MetadataGroup::new(n_!("Tags"));
    if let Some(title) = tag.title() {
        tags.push_text("tags.title", n_!("Title"), &title);
    }
    if let Some(artist) = tag.artist() {
        tags.push_text("tags.artist", n_!("Artist"), &artist);
    }
    if let Some(album) = tag.album() {
        tags.push_text("tags.album", n_!("Album"), &album);
    }
    if let Some(album_artist) = text(tag, ItemKey::AlbumArtist) {
        tags.push_text("tags.album_artist", n_!("Album artist"), album_artist);
    }
    if let Some(date) = text(tag, ItemKey::RecordingDate)
        .or_else(|| text(tag, ItemKey::Year))
        .or_else(|| text(tag, ItemKey::ReleaseDate))
    {
        tags.push_text("tags.date", n_!("Date"), date);
    }
    if let Some(track) = number_of(tag.track(), tag.track_total()) {
        tags.push("tags.track", n_!("Track"), track);
    }
    if let Some(disc) = number_of(tag.disk(), tag.disk_total()) {
        tags.push("tags.disc", n_!("Disc"), disc);
    }
    if let Some(genre) = tag.genre() {
        tags.push_text("tags.genre", n_!("Genre"), &genre);
    }
    if let Some(comment) = tag.comment() {
        tags.push_text("tags.comment", n_!("Comment"), &comment);
    }
    (!tags.fields.is_empty()).then_some(tags)
}
