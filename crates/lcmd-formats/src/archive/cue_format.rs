//! CD images: CUE sheets with their track files (`archive/cue`) and raw CD
//! images without a sheet (`archive/bin`), read by [`super::cue`]; the file
//! system of a data track by the ISO 9660 reader ([`super::iso_format`]).
use std::any::Any;
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::VfsError;
use crate::i18n::{Fill, gettext};
use crate::location::Location;
use crate::n_;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::vfs::ReadSeek;
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};

use super::cue::{self, CueError, CueSheet, Track, TrackFile, WAV_HEADER, sheet};
use super::iso::{self, DiscKind};
use super::iso_format::{IsoState, index_volume, open_volume_member};
use super::vdisk::Siblings;
use super::{
    ArchiveFormat, ArchiveInput, IndexBuilder, LinkRoot, Member, OpenContext, Probe, Suffixes,
    archive_traits, keys, property_descriptors,
};

/// [`Member::aux`] of the WAV file of an audio track ([`Member::offset`] is the
/// track's number in the layout). Files of a data track's file system have 0.
const AUDIO_MEMBER: u64 = 1;

/// Refused for a CUE sheet inside another archive.
pub const NESTED_MESSAGE: &str =
    n_!("a cue sheet inside another archive must be unpacked first, with its track files");
/// Refused for a data track with a UDF file system.
pub const UDF_MESSAGE: &str =
    n_!("UDF file systems in BIN images cannot be read; convert the image to ISO first");
/// Refused for a data track without a known file system.
pub const NO_FILE_SYSTEM_MESSAGE: &str = n_!("no ISO 9660 file system found in this data track");

/// What a CD image is opened from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// A CUE sheet: the tracks are in files next to it.
    Sheet,
    /// A raw CD image (2352-byte sectors) without a sheet: one data track.
    Raw,
}

/// CD images, read-only: a CUE sheet (`.cue`, `archive/cue`) with its `BINARY`,
/// `MOTOROLA` or PCM `WAVE` track files, which must lie next to the sheet
/// (plain file names; a name differing only in letter case, or the one `.bin`
/// file named like the sheet, is used when the named file is missing), or a raw
/// CD image without a sheet (`archive/bin`: 2352-byte sectors starting with the
/// sync pattern, detected by content whatever the name, opened when its first
/// track holds an ISO 9660 file system).
///
/// Layout: an image with a single data track shows that track's ISO 9660 file
/// system at the root, as an `.iso` does. Otherwise every track is at the root:
/// a data track as the folder `Track NN` (its file system, read when the folder
/// is first listed), an audio track as `Track NN.wav` (a WAV header in front of
/// the track's audio, little-endian samples), so audio CDs and mixed-mode
/// discs (games with music tracks) read naturally. The sheet's `TITLE` is the
/// volume label; track titles and performers are the `archive.comment`, the
/// track mode the `archive.method`.
///
/// A sheet inside another archive is refused (its track files cannot be looked
/// up there); a raw image inside another archive opens. The index is cached
/// with the sheet's fingerprint: a track file changed later fails to read
/// rather than return other data (its size is checked when it is opened).
#[derive(Clone, Copy, Debug)]
pub struct CueFormat {
    source: Source,
}

impl CueFormat {
    /// CUE sheets with their track files.
    pub const SHEET: Self = Self {
        source: Source::Sheet,
    };
    /// Raw CD images without a sheet.
    pub const RAW: Self = Self {
        source: Source::Raw,
    };
}

/// A track file next to the sheet: the name it was found under and its size.
pub(super) struct SourceFile {
    pub(super) name: String,
    len: u64,
}

/// What reading members needs: the track files, the tracks, and the file
/// system at the root (an image with a single data track).
struct CueState {
    /// Empty for a raw image (its one file is the archive).
    files: Vec<SourceFile>,
    tracks: Vec<Track>,
    root: Option<IsoState>,
}

/// The file system of a data track listed as a folder.
struct TrackFs {
    track: usize,
    iso: IsoState,
}

fn cue_error(builder: &IndexBuilder<'_>, error: CueError) -> VfsError {
    match error {
        CueError::Io(error) => builder.read_error(error),
        CueError::Invalid(reason) => builder.invalid(&gettext(&reason)),
    }
}

/// The sheet in `reader`, of `size` bytes.
pub(super) fn read_sheet(reader: &mut dyn ReadSeek, size: u64) -> Result<CueSheet, CueError> {
    if size > sheet::MAX_SHEET_BYTES {
        return Err(CueError::Invalid(Cow::Borrowed(n_!(
            "the cue sheet is too large"
        ))));
    }
    reader.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    reader
        .take(sheet::MAX_SHEET_BYTES + 1)
        .read_to_end(&mut bytes)?;
    sheet::parse(&bytes).map_err(CueError::Invalid)
}

/// Opens the track file `name` of the sheet at `cue` (`only`: it is the
/// sheet's only file, so the `.bin` named like the sheet may stand in for it).
fn open_track_file(
    siblings: &Siblings,
    cue: &Path,
    name: &str,
    only: bool,
) -> Result<(String, std::fs::File), CueError> {
    if !Siblings::is_plain_name(name) {
        // Translators: {name} is a file name from a cue sheet.
        return Err(CueError::Invalid(Cow::Owned(
            gettext("the cue sheet refers to a file outside its folder: {name}")
                .fill(&[("name", &name)]),
        )));
    }
    let missing = || {
        // Translators: {name} is a file name from a cue sheet.
        CueError::Invalid(Cow::Owned(
            gettext("the track file {name} of the cue sheet was not found")
                .fill(&[("name", &name)]),
        ))
    };
    match siblings.open_ignoring_case(name) {
        Ok(found) => Ok(found),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let stem = cue.file_stem().and_then(|stem| stem.to_str());
            match stem {
                Some(stem) if only => siblings
                    .open_ignoring_case(&format!("{stem}.bin"))
                    .map_err(|_| missing()),
                _ => Err(missing()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

/// The track files of `sheet` (at `cue`) and where their sectors are.
pub(super) fn open_files(
    sheet: &CueSheet,
    cue: &Path,
) -> Result<(Vec<SourceFile>, Vec<TrackFile>), CueError> {
    let siblings = Siblings::of(cue).ok_or(CueError::Invalid(Cow::Borrowed(n_!(
        "the cue sheet refers to a file that cannot be read"
    ))))?;
    let only = sheet.files.len() == 1;
    let mut sources = Vec::with_capacity(sheet.files.len());
    let mut infos = Vec::with_capacity(sheet.files.len());
    for file in &sheet.files {
        let (name, mut handle) = open_track_file(&siblings, cue, &file.name, only)?;
        let len = handle.metadata()?.len();
        infos.push(TrackFile::open(&mut handle, len, file.kind)?);
        sources.push(SourceFile { name, len });
    }
    Ok((sources, infos))
}

/// The name of a track at the root.
fn track_name(track: &Track) -> String {
    if track.mode.is_audio() {
        format!("Track {:02}.wav", track.number)
    } else {
        format!("Track {:02}", track.number)
    }
}

/// "Performer – Title" of a track, or what there is of it.
fn track_comment(track: &Track) -> Option<String> {
    match (&track.performer, &track.title) {
        (Some(performer), Some(title)) => Some(format!("{performer} – {title}")),
        (Some(text), None) | (None, Some(text)) => Some(text.clone()),
        (None, None) => None,
    }
}

impl CueFormat {
    /// File `file` of an image indexed into `state` (`input` is the archive,
    /// `archive` its location).
    fn open_file(
        self,
        state: &CueState,
        file: usize,
        input: ArchiveInput<'_>,
        archive: &Location,
    ) -> io::Result<Box<dyn ReadSeek + Send>> {
        if self.source == Source::Raw {
            return input
                .into_reader()
                .ok_or_else(|| io::Error::other("CD images are read through a reader"));
        }
        let source = state
            .files
            .get(file)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad CD image track"))?;
        let siblings = match archive {
            Location::Local(path) => Siblings::of(path),
            _ => None,
        }
        .ok_or_else(|| io::Error::other(gettext(NESTED_MESSAGE)))?;
        let handle = siblings.open(&source.name)?;
        if handle.metadata()?.len() != source.len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                gettext("a track file of the cue sheet changed since the sheet was read"),
            ));
        }
        Ok(Box::new(handle))
    }

    /// Adds the ISO 9660 file system of the data `track` (in `file`) to
    /// `builder` under `prefix`.
    fn index_track(
        builder: &mut IndexBuilder<'_>,
        track: &Track,
        file: Box<dyn ReadSeek + Send>,
        prefix: &str,
    ) -> Result<(IsoState, Option<String>), VfsError> {
        let mut reader = track.reader(file);
        let ids = iso::descriptor_ids(&mut reader, track.data_len())
            .map_err(|error| builder.read_error(error))?;
        match iso::classify(&ids) {
            Some(DiscKind::Iso9660) => {}
            Some(DiscKind::Udf) => return Err(builder.invalid(&gettext(UDF_MESSAGE))),
            None => return Err(builder.invalid(&gettext(NO_FILE_SYSTEM_MESSAGE))),
        }
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|error| builder.read_error(error))?;
        index_volume(builder, &mut reader, track.data_len(), prefix)
    }
}

impl ArchiveFormat for CueFormat {
    fn kind(&self) -> FsKind {
        match self.source {
            Source::Sheet => FsKind::from_static("archive/cue"),
            Source::Raw => FsKind::from_static("archive/bin"),
        }
    }

    fn label(&self) -> Cow<'static, str> {
        match self.source {
            Source::Sheet => Cow::Borrowed(n_!("CUE disc image")),
            Source::Raw => Cow::Borrowed(n_!("Raw CD image")),
        }
    }

    fn suffixes(&self) -> Suffixes<'_> {
        match self.source {
            Source::Sheet => Suffixes::Static(&[".cue"]),
            // `.bin` names many other things: detected by content only.
            Source::Raw => Suffixes::Static(&[]),
        }
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        match self.source {
            Source::Sheet => {
                probe.has_suffix(".cue")
                    && sheet::plausible(probe.head, probe.size <= probe.head.len() as u64)
            }
            Source::Raw => cue::raw_track(probe.head, probe.size).is_some(),
        }
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut reader = input
            .into_reader()
            .ok_or_else(|| builder.invalid(crate::n_!("CD images are read through a reader")))?;
        let size = builder.archive_size();
        let (files, tracks, sheet_title) = match self.source {
            Source::Sheet => {
                let Location::Local(cue) = builder.location().clone() else {
                    return Err(builder.invalid(&gettext(NESTED_MESSAGE)));
                };
                let sheet =
                    read_sheet(reader.as_mut(), size).map_err(|error| cue_error(builder, error))?;
                let (files, infos) =
                    open_files(&sheet, &cue).map_err(|error| cue_error(builder, error))?;
                let tracks =
                    cue::layout(&sheet, &infos).map_err(|error| cue_error(builder, error))?;
                (files, tracks, sheet.title)
            }
            Source::Raw => {
                let mut head = [0; 16];
                reader
                    .seek(SeekFrom::Start(0))
                    .and_then(|_| reader.read_exact(&mut head))
                    .map_err(|error| builder.read_error(error))?;
                let track = cue::raw_track(&head, size)
                    .ok_or_else(|| builder.invalid(&gettext(n_!("not a raw CD image"))))?;
                (Vec::new(), vec![track], None)
            }
        };
        // Members are stored in the track files: as large as those allow.
        let stored = files
            .iter()
            .fold(size, |total, file| total.saturating_add(file.len))
            .saturating_add(WAV_HEADER.saturating_mul(tracks.len() as u64));
        builder.allow_stored(stored);
        let mut state = CueState {
            files,
            tracks,
            root: None,
        };
        if let [track] = state.tracks.as_slice()
            && !track.mode.is_audio()
        {
            let track = track.clone();
            let file = match self.source {
                Source::Raw => reader,
                Source::Sheet => self
                    .open_file(
                        &state,
                        track.file,
                        ArchiveInput::Reader(reader),
                        &builder.location().clone(),
                    )
                    .map_err(|error| builder.read_error(error))?,
            };
            let (iso, label) = Self::index_track(builder, &track, file, "")?;
            if let Some(label) = &label {
                builder.set_label(label);
            }
            state.root = Some(iso);
            builder.set_state(Arc::new(state));
            return Ok(());
        }
        for (number, track) in (0_u64..).zip(&state.tracks) {
            builder.check_cancelled()?;
            let method = Some(builder.intern(track.mode.name()));
            let comment = track_comment(track).map(|comment| builder.intern(&comment));
            let name = track_name(track);
            if track.mode.is_audio() {
                let member = Member {
                    offset: number,
                    aux: AUDIO_MEMBER,
                    method,
                    comment,
                    ..Member::file(track.wav_len())
                };
                builder.add_stored(name.as_bytes(), member)?;
            } else {
                let member = Member {
                    method,
                    comment,
                    ..Member::directory()
                };
                builder.add_deferred(name.as_bytes(), member, number)?;
            }
        }
        if let Some(title) = &sheet_title {
            builder.set_label(title);
        }
        builder.set_state(Arc::new(state));
        Ok(())
    }

    fn index_deferred(
        &self,
        input: ArchiveInput<'_>,
        key: u64,
        state: Option<&(dyn Any + Send + Sync)>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let state = state
            .and_then(|state| state.downcast_ref::<CueState>())
            .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                "CD image index is missing its tracks"
            )))?;
        let number = usize::try_from(key).unwrap_or(usize::MAX);
        let track = state
            .tracks
            .get(number)
            .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                "unknown CD image track"
            )))?;
        let archive = builder.location().clone();
        let file = self
            .open_file(state, track.file, input, &archive)
            .map_err(|error| builder.read_error(error))?;
        let (iso, _) = Self::index_track(builder, track, file, &track_name(track))?;
        // As for the links of a disc image.
        let prefix = builder.prefix().to_path_buf();
        builder.link_root(&prefix, LinkRoot::Archive);
        builder.set_state(Arc::new(TrackFs { track: number, iso }));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let state = context
            .state
            .and_then(|state| state.downcast_ref::<CueState>())
            .ok_or_else(|| io::Error::other("CD image index is missing its tracks"))?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad CD image member");
        if member.aux == AUDIO_MEMBER {
            let track = usize::try_from(member.offset)
                .ok()
                .and_then(|number| state.tracks.get(number))
                .ok_or_else(bad)?;
            let file = self.open_file(state, track.file, input, context.archive)?;
            let header = cue::wav_header(track.data_len());
            return Ok(Box::new(io::Cursor::new(header).chain(track.reader(file))));
        }
        let (number, iso) = match context
            .subtree_state
            .and_then(|state| state.downcast_ref::<TrackFs>())
        {
            Some(subtree) => (subtree.track, &subtree.iso),
            None => (0, state.root.as_ref().ok_or_else(bad)?),
        };
        let track = state.tracks.get(number).ok_or_else(bad)?;
        let file = self.open_file(state, track.file, input, context.archive)?;
        open_volume_member(track.reader(file), member, Some(iso))
    }

    fn traits(&self) -> FsTraits {
        let mut traits = archive_traits(PermissionModel::Posix, Duration::from_secs(1));
        traits.names.forbid_control_chars = true;
        traits
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            keys::METHOD,
            keys::COMMENT,
            standard_keys::UNIX_MODE,
            standard_keys::UNIX_UID,
            standard_keys::UNIX_GID,
        ])
    }

    fn nested_message(&self) -> Cow<'static, str> {
        Cow::Borrowed(NESTED_MESSAGE)
    }
}
