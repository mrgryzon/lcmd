use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

use crate::VfsError;

use super::PackFormat;
use super::names::{invalid, io_error};

/// An error about the volumes of a multipart archive, for `archive`.
pub(super) fn volume_error(
    archive: &Path,
    error: crate::vfs::archive::volumes::VolumeError,
) -> VfsError {
    match error {
        crate::vfs::archive::volumes::VolumeError::Io(error) => io_error(archive, error),
        other => invalid(archive, other.to_string()),
    }
}

/// The parts of the split file whose first part is `path` (`name.zip.001`,
/// …; [`crate::vfs::archive::volumes::VolumeKind::Joined`]), if it is one.
pub(super) fn joined_set(
    path: &Path,
) -> Result<Option<crate::vfs::archive::volumes::VolumeSet>, VfsError> {
    use crate::vfs::archive::volumes;
    let joined = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(volumes::volume_kind)
        == Some(volumes::VolumeKind::Joined);
    if !joined {
        return Ok(None);
    }
    Ok(volumes::open(path)
        .map_err(|error| volume_error(path, error))?
        .filter(|set| set.kind() == volumes::VolumeKind::Joined))
}

/// An archive file read by Unpack and Test: the file, or the parts of a
/// split file joined.
pub(super) type ArchiveInput = Box<dyn crate::vfs::ReadSeek + Send>;

/// The archive file `path` to read, and its size: for the first part of a
/// split file all its parts one after the other, else the file itself.
pub(super) fn open_archive_input(path: &Path) -> Result<(ArchiveInput, u64), VfsError> {
    if let Some(set) = joined_set(path)? {
        return Ok((Box::new(set.joined_reader()), set.total_len()));
    }
    let file = File::open(path).map_err(|error| io_error(path, error))?;
    let len = file
        .metadata()
        .map_err(|error| io_error(path, error))?
        .len();
    Ok((Box::new(file), len))
}

/// The compressed size of the archive `archive`: of all its volumes for the
/// main volume of a multipart archive (the ratio limits compare it with
/// what the members declare).
pub(super) fn archive_len(archive: &Path) -> Result<u64, VfsError> {
    match crate::vfs::archive::volumes::open(archive) {
        Ok(Some(set)) => Ok(set.total_len()),
        _ => Ok(fs::metadata(archive)
            .map_err(|error| io_error(archive, error))?
            .len()),
    }
}

/// What Unpack and Test read for the archive `archive`: the main volume of
/// its multipart set (`archive` itself for archives in one file; a later
/// volume gives the main one, a missing volume is refused naming it) and
/// its format, also of the archive after the program of a self-extracting
/// archive. Spanned ZIP archives are read by 7-Zip (as
/// [`PackFormat::SevenZip`]), which finds their volumes.
pub(super) fn read_source(archive: &Path) -> Result<(PathBuf, PackFormat), VfsError> {
    use crate::vfs::archive::{sfx, volumes};
    let main = volumes::main_volume(archive).unwrap_or_else(|| archive.to_path_buf());
    let set = volumes::open(&main).map_err(|error| volume_error(archive, error))?;
    let kind = set.as_ref().map(volumes::VolumeSet::kind);
    if kind == Some(volumes::VolumeKind::ZipSpanned) {
        return Ok((main, PackFormat::SevenZip));
    }
    let name = set
        .as_ref()
        .and_then(volumes::VolumeSet::joined_name)
        .map_or_else(|| main.clone(), |name| main.with_file_name(name));
    let (mut input, size) = open_archive_input(&main)?;
    let mut magic = [0; 4];
    let read = input
        .read(&mut magic)
        .map_err(|error| io_error(&main, error))?;
    // A self-extracting archive, also the first volume of a RAR set.
    if matches!(
        kind,
        None | Some(volumes::VolumeKind::RarParts | volumes::VolumeKind::RarOld)
    ) && sfx::is_program(&magic[..read])
    {
        let payload = sfx::scan(&mut input, size).map_err(|error| io_error(&main, error))?;
        let format = match payload {
            Some(sfx::Payload::SevenZip { .. }) => PackFormat::SevenZip,
            Some(sfx::Payload::Rar { .. }) => PackFormat::Rar,
            Some(sfx::Payload::Zip) => PackFormat::Zip,
            // Images are read by `fat_image`, not here.
            Some(sfx::Payload::SquashFs { .. } | sfx::Payload::AppImage(_)) | None => {
                return Err(invalid(&main, "unsupported archive format"));
            }
        };
        return Ok((main, format));
    }
    input.rewind().map_err(|error| io_error(&main, error))?;
    let format = detect_format(&name, &mut input)?;
    Ok((main, format))
}

pub(super) fn has_suffix_ignore_ascii_case(value: &str, suffix: &str) -> bool {
    value
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| value.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

pub(super) fn detect_format<R: Read + Seek + ?Sized>(
    path: &Path,
    reader: &mut R,
) -> Result<PackFormat, VfsError> {
    let mut magic = [0; 6];
    let count = reader
        .read(&mut magic)
        .map_err(|error| io_error(path, error))?;
    reader.rewind().map_err(|error| io_error(path, error))?;
    let name = path.to_string_lossy();
    if magic[..count].starts_with(b"7z\xbc\xaf'\x1c") || has_suffix_ignore_ascii_case(&name, ".7z")
    {
        Ok(PackFormat::SevenZip)
    } else if magic[..count].starts_with(b"Rar!\x1a\x07")
        || has_suffix_ignore_ascii_case(&name, ".rar")
    {
        Ok(PackFormat::Rar)
    } else if magic[..count].starts_with(b"PK\x03\x04")
        || magic[..count].starts_with(b"PK\x05\x06")
        || magic[..count].starts_with(b"PK\x07\x08")
    {
        Ok(PackFormat::Zip)
    } else if magic[..count].starts_with(&[0x1f, 0x8b])
        || has_suffix_ignore_ascii_case(&name, ".tar.gz")
    {
        Ok(PackFormat::TarGz)
    } else if magic[..count].starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0])
        || has_suffix_ignore_ascii_case(&name, ".tar.xz")
    {
        Ok(PackFormat::TarXz)
    } else if magic[..count].starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
        || has_suffix_ignore_ascii_case(&name, ".tar.zst")
        || has_suffix_ignore_ascii_case(&name, ".tar.zstd")
    {
        Ok(PackFormat::TarZst)
    } else if magic[..count].starts_with(b"BZh")
        || has_suffix_ignore_ascii_case(&name, ".tar.bz2")
        || has_suffix_ignore_ascii_case(&name, ".tbz2")
    {
        Ok(PackFormat::TarBz2)
    } else if has_suffix_ignore_ascii_case(&name, ".tar") {
        Ok(PackFormat::Tar)
    } else if has_suffix_ignore_ascii_case(&name, ".tgz") {
        Ok(PackFormat::TarGz)
    } else if file_has_tar_magic(reader)? {
        Ok(PackFormat::Tar)
    } else {
        Err(invalid(path, "unsupported archive format"))
    }
}

pub(super) fn file_has_tar_magic<R: Read + Seek + ?Sized>(file: &mut R) -> Result<bool, VfsError> {
    file.seek(io::SeekFrom::Start(257))
        .map_err(|error| VfsError::from_io(&"archive", error))?;
    let mut magic = [0; 5];
    let count = file
        .read(&mut magic)
        .map_err(|error| VfsError::from_io(&"archive", error))?;
    file.rewind()
        .map_err(|error| VfsError::from_io(&"archive", error))?;
    Ok(count == magic.len() && &magic == b"ustar")
}
