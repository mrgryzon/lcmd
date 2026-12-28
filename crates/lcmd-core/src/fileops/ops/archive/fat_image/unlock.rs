//! Unlocking the encrypted images and volumes that Unpack and Test meet.
//!
//! A locked image (encrypted QCOW2 or VDI) or volume (LUKS, `BitLocker`) asks
//! for its password through the job's question channel
//! ([`JobCtx::volume_password`]): the session's remembered password first, then
//! the user, who may also skip the volume or cancel the job. A wrong password
//! asks again. The key derivation runs here, in the job thread, and honours the
//! job's cancel token where it can ([`LockedImage::unlock`],
//! [`LockedVolume::unlock`]). The unlocked key goes into the archive file
//! system's key cache (in memory only, keyed by image, volume and header) so
//! that the planning and the running phase of a job, and the panel, unlock
//! once. Passwords and decrypted bytes are never written anywhere.
//!
//! An encrypted folder of a file system (fscrypt on ext4) asks the same way,
//! under the folder's location, and its key goes into the folder key cache
//! ([`crate::vfs::archive::ArchiveVfs::folder_key_cache`]).
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::Arc;

use crate::jobs::JobCtx;
use crate::location::ArchivePath;
use crate::vfs::archive::fat::Region;
use crate::vfs::archive::vdisk::crypt::{
    DAMAGED_HEADER, EncryptedVolume, LockedImage, UnlockError, key_id,
};
use crate::vfs::archive::vdisk::volume_manager::{self, Found, depth};
use crate::vfs::archive::vdisk::{
    self, Disk, DiskError, FILE_SYSTEMS, FileRef, FileSystem, Layer, MAX_LAYERS, Volume, VolumeFs,
};
use crate::{Location, VfsError};

use super::{disk_error, io_error};

/// Where the password of the image at `path` is remembered and asked for: the
/// image itself, or the folder of the encrypted partition `folder` in it (as the
/// panel does).
pub(super) fn password_location(path: &Path, folder: &str) -> Location {
    if folder.is_empty() {
        Location::local(path)
    } else {
        Location::Archive {
            container: Box::new(Location::local(path)),
            inner: ArchivePath(folder.into()),
        }
    }
}

/// The result of unlocking.
pub(super) enum Unlocked<T> {
    Open(T),
    /// The user skipped it.
    Skipped,
}

/// The password loop shared by images and volumes: asks (or takes the
/// remembered password) until `try_unlock` does not say it is wrong.
fn with_password<T>(
    ctx: &JobCtx,
    path: &Path,
    location: &Location,
    mut try_unlock: impl FnMut(&[u8]) -> Result<T, UnlockError>,
) -> Result<Unlocked<T>, VfsError> {
    let mut wrong = false;
    loop {
        let Some(password) = ctx.volume_password(location, wrong)? else {
            return Ok(Unlocked::Skipped);
        };
        match try_unlock(password.as_bytes()) {
            Ok(unlocked) => return Ok(Unlocked::Open(unlocked)),
            Err(UnlockError::WrongPassword) => wrong = true,
            Err(UnlockError::Disk(DiskError::Cancelled)) => return Err(VfsError::Cancelled),
            Err(UnlockError::Disk(error)) => return Err(disk_error(path, error)),
        }
    }
}

/// The disk of the locked image at `path`, unlocked.
pub(super) fn unlock_image(
    path: &Path,
    file: &mut dyn crate::vfs::ReadSeek,
    disk: &Disk,
    lock: &dyn LockedImage,
    ctx: &JobCtx,
) -> Result<Unlocked<Disk>, VfsError> {
    let location = password_location(path, "");
    if ctx.volume_declined(&location) {
        return Ok(Unlocked::Skipped);
    }
    let keys = ctx.registry.archives().key_cache().clone();
    let id = key_id(&location, Region::whole(disk.size), &lock.header_digest());
    if let Some(decryption) = keys.get(&id) {
        return Ok(Unlocked::Open(disk.unlocked(decryption)));
    }
    let unlocked = with_password(ctx, path, &location, |password| {
        lock.unlock(disk, &mut *file, password, &ctx.cancel)
    })?;
    Ok(match unlocked {
        Unlocked::Open(decryption) => {
            keys.insert(id, decryption.clone());
            Unlocked::Open(disk.unlocked(decryption))
        }
        Unlocked::Skipped => Unlocked::Skipped,
    })
}

/// A file system in an unlocked encrypted volume.
pub(super) struct OpenVolume {
    /// Its folder relative to the volume's: empty for the file system of the
    /// volume, a logical volume's folder for a volume group inside it.
    pub folder: String,
    /// The layers of its bytes over the disk (the decrypted payload).
    pub layers: Vec<Layer>,
    pub fs: Arc<dyn VolumeFs>,
}

/// What became of an encrypted volume.
pub(super) enum Volumes {
    /// Unlocked: its file systems, and the folders (relative to the volume's)
    /// of the logical volumes in it that cannot be read, with the reason.
    Open(Vec<OpenVolume>, Vec<(String, String)>),
    /// The user skipped it.
    Skipped,
    /// It cannot be read, for this reason (translated).
    Unreadable(String),
}

/// A volume that cannot be read for `error`: its reason, or the error itself
/// when it ends the job (cancelling, reading the image).
fn unreadable(path: &Path, error: DiskError) -> Result<Volumes, VfsError> {
    match error {
        DiskError::Cancelled => Err(VfsError::Cancelled),
        DiskError::Io(error) => Err(io_error(path, error)),
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => {
            Ok(Volumes::Unreadable(crate::i18n::gettext(&reason)))
        }
        DiskError::Refused(refusal) => Ok(Volumes::Unreadable(refusal.message)),
    }
}

/// What became of an encrypted folder.
pub(super) enum Folder {
    /// Unlocked: a file system that lists its contents (paths relative to the
    /// folder) and reads them decrypted.
    Open(Arc<dyn VolumeFs>),
    /// The user skipped it.
    Skipped,
    /// It cannot be read, for this reason (translated).
    Unreadable(String),
}

/// Unlocks the encrypted folder `folder` (its path in the image at `path`,
/// `file` its entry's [`crate::vfs::archive::vdisk::VolumeEntry::file`]) of
/// the file system `fs`, whose bytes `volume` reads.
pub(super) fn unlock_folder(
    path: &Path,
    volume: &mut dyn crate::vfs::ReadSeek,
    fs: &dyn VolumeFs,
    folder: &str,
    file: FileRef,
    ctx: &JobCtx,
) -> Result<Folder, VfsError> {
    let location = password_location(path, folder);
    if ctx.volume_declined(&location) {
        return Ok(Folder::Skipped);
    }
    let lock = match fs.folder_lock(&mut *volume, file) {
        Ok(lock) => lock,
        Err(error) => return unreadable_folder(path, error),
    };
    let keys = ctx.registry.archives().folder_key_cache().clone();
    let id = key_id(&location, Region::whole(0), &lock.header_digest());
    let key = if let Some(key) = keys.get(&id) {
        key
    } else {
        let mut wrong = false;
        loop {
            let Some(password) = ctx.folder_password(&location, wrong)? else {
                return Ok(Folder::Skipped);
            };
            match lock.unlock(password.as_bytes(), &ctx.cancel) {
                Ok(key) => {
                    keys.insert(id, key.clone());
                    break key;
                }
                Err(UnlockError::WrongPassword) => wrong = true,
                // Damaged metadata makes only this folder unreadable.
                Err(UnlockError::Disk(error)) => return unreadable_folder(path, error),
            }
        }
    };
    match fs.open_folder(volume, file, &key) {
        Ok(view) => Ok(Folder::Open(view)),
        Err(error) => unreadable_folder(path, error),
    }
}

/// A folder that cannot be read for `error`: its reason, or the error itself
/// when it ends the job.
fn unreadable_folder(path: &Path, error: DiskError) -> Result<Folder, VfsError> {
    Ok(match unreadable(path, error)? {
        Volumes::Unreadable(reason) => Folder::Unreadable(reason),
        Volumes::Open(..) | Volumes::Skipped => Folder::Skipped,
    })
}

/// Unlocks the `format` volume `volume` of the disk read through `reader` and
/// opens the file system inside it.
pub(super) fn unlock_volume<R: Read + Seek + Send>(
    path: &Path,
    reader: &mut R,
    volume: &Volume,
    format: &'static dyn EncryptedVolume,
    ctx: &JobCtx,
) -> Result<Volumes, VfsError> {
    let location = password_location(path, &volume.folder);
    if ctx.volume_declined(&location) {
        return Ok(Volumes::Skipped);
    }
    let region = volume.region;
    if depth(&volume.layers) >= MAX_LAYERS {
        return Ok(Volumes::Unreadable(crate::i18n::gettext(
            volume_manager::TOO_DEEP,
        )));
    }
    let locked = match format.open(&mut volume.reader(&mut *reader), region.len) {
        Ok(locked) => locked,
        Err(error) => return unreadable(path, error),
    };
    let inside = locked.payload();
    let payload = match (
        region.offset.checked_add(inside.offset),
        inside.offset.checked_add(inside.len),
    ) {
        (Some(offset), Some(end)) if end <= region.len => Region {
            offset,
            len: inside.len,
        },
        _ => {
            return Ok(Volumes::Unreadable(crate::i18n::gettext(DAMAGED_HEADER)));
        }
    };
    let keys = ctx.registry.archives().key_cache().clone();
    let id = key_id(&Location::local(path), region, &locked.header_digest());
    let decryption = if let Some(decryption) = keys.get(&id) {
        decryption
    } else {
        let unlocked = if locked.needs_password() {
            with_password(ctx, path, &location, |password| {
                locked.unlock(&mut volume.reader(&mut *reader), password, &ctx.cancel)
            })?
        } else {
            // A volume whose key is stored in the clear opens without asking.
            let mut bytes = volume.reader(&mut *reader);
            match locked.unlock(&mut bytes, &[], &ctx.cancel) {
                Ok(decryption) => Unlocked::Open(decryption),
                Err(UnlockError::WrongPassword) => {
                    return Ok(Volumes::Unreadable(crate::i18n::gettext(DAMAGED_HEADER)));
                }
                Err(UnlockError::Disk(error)) => return unreadable(path, error),
            }
        };
        match unlocked {
            Unlocked::Open(decryption) => {
                keys.insert(id, decryption.clone());
                decryption
            }
            Unlocked::Skipped => return Ok(Volumes::Skipped),
        }
    };
    let mut layers = volume.layers.clone();
    layers.push(Layer::Decrypted(payload, decryption));
    open_inside(path, reader, layers)
}

/// Opens the file system inside the decrypted payload `layers`, or the file
/// systems of the logical volumes of a volume group inside it.
fn open_inside<R: Read + Seek + Send>(
    path: &Path,
    reader: &mut R,
    layers: Vec<Layer>,
) -> Result<Volumes, VfsError> {
    let (mut decrypted, len) = vdisk::layered(&mut *reader, &layers);
    let found = match vdisk::identify_with(&mut decrypted, Region::whole(len), FILE_SYSTEMS) {
        Ok(found) => found,
        Err(error) => return unreadable(path, error),
    };
    let driver = match found {
        FileSystem::Readable { driver, .. } => driver,
        FileSystem::Group { manager, .. } => {
            let member = match manager.open(&mut decrypted, len) {
                Ok(member) => member,
                Err(error) => return unreadable(path, error),
            };
            drop(decrypted);
            return open_group(path, reader, &layers, len, &member);
        }
        FileSystem::Encrypted { .. } => {
            return Ok(Volumes::Unreadable(crate::i18n::gettext(
                "encrypted volumes inside encrypted volumes are not supported",
            )));
        }
        other => {
            return Ok(Volumes::Unreadable(vdisk::refusal(&other).unwrap_or_else(
                || crate::i18n::gettext("the file system of this partition is not recognized"),
            )));
        }
    };
    match driver.open(&mut decrypted, len) {
        Ok(fs) => {
            drop(decrypted);
            Ok(Volumes::Open(
                vec![OpenVolume {
                    folder: String::new(),
                    layers,
                    fs,
                }],
                Vec::new(),
            ))
        }
        Err(error) => unreadable(path, error),
    }
}

/// Opens the file systems of the logical volumes of the volume group whose
/// member `member` is the whole decrypted payload `layers` (`len` bytes).
fn open_group<R: Read + Seek + Send>(
    path: &Path,
    reader: &mut R,
    layers: &[Layer],
    len: u64,
    member: &volume_manager::GroupMember,
) -> Result<Volumes, VfsError> {
    let found = [Found {
        region: Region::whole(len),
        member,
    }];
    let group = match volume_manager::assemble(&mut *reader, layers, &found, FILE_SYSTEMS) {
        Ok(mut groups) => match groups.pop() {
            Some(Ok(group)) => group,
            Some(Err(refusal)) => return Ok(Volumes::Unreadable(refusal.message)),
            None => return Ok(Volumes::Unreadable(String::new())),
        },
        Err(error) => return unreadable(path, error),
    };
    let mut open = Vec::new();
    let mut failed = Vec::new();
    for logical in &group.volumes {
        let reason = match (&logical.unreadable, logical.driver()) {
            (Some(reason), _) => reason.clone(),
            (None, None) => {
                crate::i18n::gettext("encrypted volumes inside encrypted volumes are not supported")
            }
            (None, Some(_)) => match logical.open_fs(&mut *reader) {
                Ok(Some(fs)) => {
                    let mut layers = logical.layers.clone();
                    layers.push(Layer::Region(logical.region));
                    open.push(OpenVolume {
                        folder: logical.folder.clone(),
                        layers,
                        fs,
                    });
                    continue;
                }
                Ok(None) => String::new(),
                Err(error) => match unreadable(path, error)? {
                    Volumes::Unreadable(reason) => reason,
                    _ => String::new(),
                },
            },
        };
        failed.push((logical.folder.clone(), reason));
    }
    Ok(Volumes::Open(open, failed))
}
