use std::fs::{self};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::jobs::JobCtx;
use crate::{Location, Password, VfsError};

use super::conflicts::{Conflicts, Member};
use super::detect::{ArchiveInput, open_archive_input};
use super::disc::create_links;
use super::extract::{PendingLink, write_extracted};
use super::left_out::link_target;
use super::limits::{Limits, MAX_ARCHIVE_ENTRIES};
use super::names::{invalid, io_error, placed_member, selected_path};
use super::tar_copies::Earlier;
use super::time::zip_item_modified;
use super::{Stored, zip_code_page};
use crate::code_page::CodePage;
use crate::ops::pack_spec::Encryption;
use crate::vfs::archive::member_names::MemberNames;
use crate::vfs::archive::{MAX_LINK_TARGET_BYTES, zip_member_is_dir, zip_member_name};

/// Whether `error`, while reading a member decrypted with a password, means the password
/// was wrong: a decoder or CRC/authentication failure, or a short stream (`ZipCrypto`
/// accepts one wrong password in 256 at the start, AES one in 65536).
pub(super) fn is_decryption_failure(error: &VfsError) -> bool {
    match error {
        VfsError::Io { source, .. } => matches!(
            source.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof
        ),
        VfsError::InvalidArchive { reason, .. } => reason.contains("larger than its declared"),
        VfsError::Password(_) => true,
        _ => false,
    }
}

/// Opens member `index` of `zip` for reading: decrypted with the archive's password when
/// it is `encrypted` (the remembered one, else asked for; `wrong` asks again after a
/// refused one), and runs `read` on it. A refused password or a decryption failure in
/// `read` asks again and repeats `read`, which must not leave anything behind when it
/// fails.
pub(super) fn read_zip_member<T>(
    zip: &mut zip::ZipArchive<ArchiveInput>,
    index: usize,
    encrypted: bool,
    path: &Path,
    ctx: &JobCtx,
    mut read: impl FnMut(&mut zip::read::ZipFile<'_, ArchiveInput>) -> Result<T, VfsError>,
) -> Result<T, VfsError> {
    let archive = Location::local(path);
    let mut wrong = false;
    loop {
        let password = if encrypted {
            Some(ctx.archive_password(&archive, wrong)?)
        } else {
            None
        };
        let opened = match &password {
            Some(password) => zip.by_index_decrypt(index, password.as_bytes()),
            None => zip.by_index(index),
        };
        let mut item = match opened {
            Ok(item) => item,
            Err(zip::result::ZipError::InvalidPassword) if encrypted => {
                wrong = true;
                continue;
            }
            Err(error) => return Err(invalid(path, error.to_string())),
        };
        match read(&mut item) {
            Err(error) if encrypted && !ctx.is_cancelled() && is_decryption_failure(&error) => {
                wrong = true;
            }
            result => return result,
        }
    }
}

/// What extracting needs to know about a zip member, read without decrypting it.
pub(super) struct ZipItem {
    /// The name as the browser places it ([`zip_member_name`], decoded with
    /// the configured code page).
    pub(super) name: Vec<u8>,
    pub(super) mode: Option<u32>,
    pub(super) is_dir: bool,
    pub(super) encrypted: bool,
    pub(super) size: u64,
    pub(super) compressed: u64,
    pub(super) modified: Option<SystemTime>,
}

impl ZipItem {
    /// What the archive says about the member `entry`, shown under the name
    /// `code_page` gives.
    pub(super) fn stored<R: Read>(entry: &zip::read::ZipFile<'_, R>, code_page: CodePage) -> Self {
        Self {
            name: zip_member_name(entry, code_page).name,
            mode: entry.unix_mode(),
            is_dir: zip_member_is_dir(entry),
            encrypted: entry.encrypted(),
            size: entry.size(),
            compressed: entry.compressed_size(),
            modified: zip_item_modified(entry),
        }
    }

    /// Whether the browser lists the member as a folder (for its name): a
    /// folder entry of a file type that is not special.
    pub(super) fn names_dir(&self) -> bool {
        let type_bits = self.mode.unwrap_or(0) & 0o170_000;
        self.is_dir && matches!(type_bits, 0 | 0o100_000 | 0o040_000 | 0o120_000)
    }
}

pub(super) fn zip_item(
    zip: &mut zip::ZipArchive<ArchiveInput>,
    index: usize,
    path: &Path,
    code_page: CodePage,
) -> Result<ZipItem, VfsError> {
    let item = zip
        .by_index_raw(index)
        .map_err(|error| invalid(path, error.to_string()))?;
    Ok(ZipItem {
        name: zip_member_name(&item, code_page).name,
        mode: item.unix_mode(),
        is_dir: zip_member_is_dir(&item),
        encrypted: item.encrypted(),
        size: item.size(),
        compressed: item.compressed_size(),
        modified: zip_item_modified(&item),
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_zip(
    path: &Path,
    root: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    limits: Limits,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<(u64, u64), VfsError> {
    let (file, archive_size) = open_archive_input(path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|error| invalid(path, error.to_string()))?;
    if zip.len() > MAX_ARCHIVE_ENTRIES {
        return Err(invalid(path, "archive entry limit exceeded"));
    }
    fs::create_dir_all(root).map_err(|error| io_error(root, error))?;
    let mut links = Vec::new();
    let mut bytes_total = 0_u64;
    let mut progress = (0_u64, 0_u64);
    let mut names = MemberNames::native();
    let code_page = zip_code_page(ctx);
    for index in 0..zip.len() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let item = zip_item(&mut zip, index, path, code_page)?;
        let Some(member) = placed_member(&mut names, &item.name, item.names_dir(), path)? else {
            if selected.is_none() {
                skipped.push(Location::local(path));
            }
            continue;
        };
        if member.as_os_str().is_empty() || !selected_path(selected, &member) {
            continue;
        }
        let mode = item.mode.unwrap_or(if item.is_dir { 0o755 } else { 0o644 });
        let type_bits = mode & 0o170_000;
        let Some(target) = conflicts.place(root, &member, path, ctx, skipped)? else {
            continue;
        };
        ctx.note_member_name(&item.name, &member);
        if type_bits != 0 && !matches!(type_bits, 0o100_000 | 0o040_000 | 0o120_000) {
            // FIFOs, devices and sockets are never created.
            skipped.push(Location::local(&target));
            if !item.is_dir {
                ctx.item_done();
            }
            continue;
        }
        if !conflicts.parent(root, &target)? {
            continue;
        }
        if item.is_dir || type_bits == 0o040_000 {
            let stored = Stored {
                mode,
                times: item.modified.into(),
            };
            if conflicts.directory(&target, Some(stored))? {
                progress.1 += 1;
            }
            continue;
        }
        if type_bits == 0o120_000 {
            let contents = read_zip_member(&mut zip, index, item.encrypted, path, ctx, |entry| {
                let mut contents = Vec::new();
                Read::by_ref(entry)
                    .take(MAX_LINK_TARGET_BYTES as u64 + 1)
                    .read_to_end(&mut contents)
                    .map_err(|error| io_error(path, error))?;
                Ok(contents)
            })?;
            match link_target(&member, &contents) {
                Ok(target) => links.push(PendingLink {
                    member,
                    target,
                    modified: item.modified,
                    earlier: Earlier::default(),
                }),
                Err(reason) => {
                    conflicts.links.add(&member, reason);
                }
            }
            continue;
        }
        let size = item.size;
        bytes_total = bytes_total
            .checked_add(size)
            .ok_or_else(|| invalid(path, "archive size overflow"))?;
        // The member's own ratio, and that of all members together against
        // the archive's size (members whose data overlap each other pass the
        // first check one by one).
        limits.check(path, size, item.compressed)?;
        limits.check(path, bytes_total, archive_size)?;
        // The conflict question is asked once, before the first attempt: a wrong
        // password only repeats the reading.
        let Some(destination) = conflicts.destination(
            &target,
            &Member {
                archive: path,
                path: &member,
                size: Some(size),
                modified: item.modified,
            },
            ctx,
            skipped,
        )?
        else {
            ctx.item_done();
            continue;
        };
        let written = read_zip_member(&mut zip, index, item.encrypted, path, ctx, |entry| {
            write_extracted(
                entry,
                size,
                &destination,
                path,
                mode,
                item.modified,
                conflicts.asks_below(),
                ctx,
                &mut progress,
            )
        });
        conflicts.placed(&destination, written, ctx)?;
    }
    create_links(root, path, links, conflicts, ctx, skipped, &mut progress)?;
    conflicts.finish_folders()?;
    Ok(progress)
}

/// Encrypts a ZIP member written with `options` (AES-256 in the `WinZip` AE-2
/// format, or the legacy `ZipCrypto`) with the password, if `encryption` asks for
/// it. The zip crate borrows the password bytes; it is not copied here.
pub(super) fn encrypt_zip_member<'k>(
    options: zip::write::FullFileOptions<'k, 'static>,
    encryption: Encryption,
    password: Option<&'k Password>,
) -> zip::result::ZipResult<zip::write::FullFileOptions<'k, 'static>> {
    let Some(password) = password.filter(|password| !password.is_empty()) else {
        return match encryption {
            Encryption::None => Ok(options),
            Encryption::Aes256 | Encryption::ZipCrypto | Encryption::Own => {
                Err(zip::result::ZipError::InvalidPassword)
            }
        };
    };
    match encryption {
        Encryption::None => Ok(options),
        Encryption::Aes256 => {
            Ok(options.with_aes_encryption_bytes(zip::AesMode::Aes256, password.as_bytes()))
        }
        Encryption::ZipCrypto => zip::unstable::write::FileOptionsExt::with_deprecated_encryption(
            options,
            password.as_bytes(),
        ),
        Encryption::Own => Err(zip::result::ZipError::UnsupportedArchive(
            "an encryption of a plugin",
        )),
    }
}

/// Adds the extended timestamp field (0x5455, UTC Unix mtime) next to the
/// DOS time, which is local time and has a 2 second resolution.
pub(super) fn with_utc_mtime(
    options: zip::write::SimpleFileOptions,
    time: SystemTime,
) -> zip::result::ZipResult<zip::write::FullFileOptions<'static, 'static>> {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u32::try_from(duration.as_secs()).ok());
    match seconds {
        Some(seconds) => options.with_extended_timestamp(Some(seconds), None, None),
        None => Ok(options.into_full_options()),
    }
}
