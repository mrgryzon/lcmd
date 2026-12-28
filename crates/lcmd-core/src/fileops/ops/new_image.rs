//! "New disk image…": the name of the image and writing the new file, whole or
//! not at all and never over an existing one.

use std::io::Write;
use std::time::SystemTime;

use crate::vfs::archive::fat::has_floppy_suffix;
use crate::{CancelToken, Location, Vfs, VfsCaps, VfsError, VfsRegistry, WriteOpts};

use super::rename_sibling;

/// The file name an image typed as `name` gets: `.img` is added unless it
/// already ends in a floppy image suffix.
#[must_use]
pub fn floppy_file_name(name: &str) -> String {
    if has_floppy_suffix(&name.to_lowercase()) {
        name.to_owned()
    } else {
        format!("{name}.img")
    }
}

/// A volume serial number from the time of formatting, as DOS made them.
#[must_use]
pub fn volume_serial(now: SystemTime) -> u32 {
    let since = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = u32::try_from(since.as_secs() & u64::from(u32::MAX)).unwrap_or_default();
    seconds.rotate_left(16) ^ since.subsec_nanos()
}

/// Creates the file `location` in `directory` holding `data`. An existing name
/// is never written over, and a failure or a cancel leaves nothing behind.
///
/// Local files are written under a temporary name and renamed without
/// replacing. Other file systems that do not replace files atomically get the
/// data under a temporary name too, renamed once the name is still free.
///
/// # Errors
///
/// [`VfsError::already_exists`] when the name is taken,
/// [`VfsError::Cancelled`], or the error of the backend.
pub fn create_with_content(
    registry: &VfsRegistry,
    directory: &Location,
    location: &Location,
    data: &[u8],
    cancel: &CancelToken,
) -> Result<(), VfsError> {
    let check = || {
        if cancel.is_cancelled() {
            Err(VfsError::Cancelled)
        } else {
            Ok(())
        }
    };
    check()?;
    if let Some(path) = registry.native_path(location) {
        let (Some(folder), Some(name)) = (
            path.parent(),
            path.file_name().and_then(|name| name.to_str()),
        ) else {
            return Err(VfsError::Unsupported);
        };
        return match crate::save::create_new_file(folder, name, data) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(VfsError::already_exists(location))
            }
            Err(error) => Err(VfsError::from_io(location, error)),
        };
    }
    let vfs = registry.resolve(location);
    ensure_free(vfs.as_ref(), location)?;
    let caps = vfs.info(directory).caps;
    // An upload that only appears when it is complete needs no temporary file.
    if caps.contains(VfsCaps::ATOMIC_REPLACE) || !caps.contains(VfsCaps::RENAME) {
        let result = write(vfs.as_ref(), location, data, cancel);
        if result.is_err() && !caps.contains(VfsCaps::ATOMIC_REPLACE) {
            // Best effort: the error of the write is the one to report.
            let _ = vfs.remove(location, false);
        }
        return result;
    }
    let temporary = temporary_name(vfs.as_ref(), location)?;
    let result = write(vfs.as_ref(), &temporary, data, cancel)
        .and_then(|()| check())
        .and_then(|()| ensure_free(vfs.as_ref(), location))
        .and_then(|()| vfs.rename(&temporary, location));
    if result.is_err() {
        // Best effort, as above; there may be nothing to remove.
        let _ = vfs.remove(&temporary, false);
    }
    result
}

fn ensure_free(vfs: &dyn Vfs, location: &Location) -> Result<(), VfsError> {
    match vfs.stat(location) {
        Ok(_) => Err(VfsError::already_exists(location)),
        Err(missing) if missing.is_not_found() => Ok(()),
        Err(error) => Err(error),
    }
}

fn temporary_name(vfs: &dyn Vfs, location: &Location) -> Result<Location, VfsError> {
    let mut last = VfsError::already_exists(location);
    for index in 0..100_u32 {
        let name = format!(".lcmd-new-{}-{index}", std::process::id());
        let candidate = rename_sibling(location, &name)?;
        match ensure_free(vfs, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.is_already_exists() => last = error,
            Err(error) => return Err(error),
        }
    }
    Err(last)
}

fn write(
    vfs: &dyn Vfs,
    location: &Location,
    data: &[u8],
    cancel: &CancelToken,
) -> Result<(), VfsError> {
    let mut output = vfs.open_write_with_cancel(location, WriteOpts, cancel)?;
    for chunk in data.chunks(64 * 1024) {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        output
            .write_all(chunk)
            .map_err(|error| VfsError::from_io(location, error))?;
    }
    if cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    output.flush().map_err(|error| {
        if cancel.is_cancelled() {
            VfsError::Cancelled
        } else {
            VfsError::from_io(location, error)
        }
    })
}

#[cfg(test)]
#[path = "new_image_tests.rs"]
mod tests;
