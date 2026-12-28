//! ZIP archives, read with the `zip` crate (stored and deflate members, also
//! encrypted with `ZipCrypto` or `WinZip` AES).
use std::any::Any;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::code_page::CodePage;
use crate::n_;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::time::zip_item_modified;
use crate::vfs::CancelToken;
use crate::vfs::ReadSeek;
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};
use crate::{Password, VfsError};

use super::{
    ArchiveFormat, ArchiveInput, IndexBuilder, MAX_LINK_TARGET_BYTES, Member, OpenContext, Probe,
    SpecialFile, Suffixes, archive_traits, keys, property_descriptors,
};

const STORED: &str = "stored";
const DEFLATE: &str = "deflate";
const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFLNK: u32 = 0o120_000;

/// ZIP archives (`archive/zip`). Members may be stored or deflate-compressed; other
/// methods make indexing fail. Symbolic links are listed with their target (read
/// during indexing, at most [`MAX_LINK_TARGET_BYTES`]; unknown for encrypted links),
/// devices, FIFOs, sockets and unknown file types as special files; none of them is
/// ever opened. Times come from the extended
/// timestamp field (UTC) or else the DOS time (local time, 2 s resolution).
///
/// Encrypted members (`ZipCrypto`, AES-128/192/256 in the `WinZip` AE-1 and AE-2 formats)
/// are listed with `archive.encrypted` and decrypted by the `zip` crate with the
/// archive's password ([`OpenContext::password`]) on a worker thread. A wrong password
/// is noticed when the member is opened (the password check value: `ZipCrypto` accepts
/// one wrong password in 256, AES one in 65536) or at its end (the CRC-32, or the
/// authentication code of AES): the last chunk of the member is only passed on after
/// that check, so a wrong password never yields complete-looking data.
#[derive(Clone, Copy, Debug, Default)]
pub struct ZipFormat;

/// What indexing keeps for reading encrypted members: the index of each one in the
/// central directory, by its data offset ([`Member::offset`]).
#[derive(Debug, Default)]
struct ZipState {
    encrypted: HashMap<u64, usize>,
}

/// The AE-x vendor version (1 or 2) of an AES-encrypted member, from its extra field
/// (0x9901: vendor version, "AE", strength, method).
fn aes_vendor_version<R: Read>(file: &zip::read::ZipFile<'_, R>) -> Option<u16> {
    file.extra_data_fields().find_map(|field| match field {
        zip::ExtraField::AeXEncryption(aes) => {
            let mut bytes = Vec::new();
            aes.write(&mut bytes).ok()?;
            let version = bytes.get(4..6)?;
            Some(u16::from_le_bytes([version[0], version[1]]))
        }
        _ => None,
    })
}

/// The data of the unencrypted link member `index` (its target), at most
/// [`MAX_LINK_TARGET_BYTES`]; `None` when it cannot be read whole and checked
/// (CRC-32) within that bound.
fn link_target_data<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, index: usize) -> Option<Vec<u8>> {
    let file = zip.by_index(index).ok()?;
    let mut data = Vec::new();
    file.take(MAX_LINK_TARGET_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() <= MAX_LINK_TARGET_BYTES).then_some(data)
}

/// The ZIP local/central/end signatures an archive starts with.
pub fn has_zip_magic(magic: &[u8]) -> bool {
    magic.starts_with(b"PK\x03\x04")
        || magic.starts_with(b"PK\x05\x06")
        || magic.starts_with(b"PK\x07\x08")
}

/// The general purpose flag (bit 11) of a ZIP member whose name and comment
/// are UTF-8.
const UTF8_FLAG: u16 = 0x0800;

/// The name of a ZIP member as the index, Unpack and Pack place it
/// ([`super::member_names`]), decoded in this order:
///
/// 1. the UTF-8 flag (bit 11) is set: the name as stored (UTF-8; bytes that
///    are not stay as they are, see [`super::member_names`]);
/// 2. a valid Info-ZIP Unicode Path extra field (0x7075, version 1, the CRC-32
///    of the stored name matches): its UTF-8 name (the `zip` crate puts it in
///    place of the stored name and sets the flag, so this is rule 1);
/// 3. the stored bytes are UTF-8 (many tools write UTF-8 without the flag):
///    as they are;
/// 4. otherwise the stored bytes in the DOS code page `code_page`
///    ([`ArchivesConfig::zip_code_page`](crate::ArchivesConfig::zip_code_page)),
///    or as they are when the code page leaves one of them undefined.
///
/// Decoding keeps ASCII, so `/`, `.` and every other character that gives a
/// name its structure stay where they were: the safety rules apply to the
/// decoded name the same way.
///
/// In a member written on DOS, Windows or OS/2 ([`backslash_separates`]), `\`
/// then becomes `/`: such tools (Windows PowerShell 5.1 `Compress-Archive`,
/// that is .NET Framework, among them) store `dir\file` although the format
/// asks for `/`, and these systems allow no `\` in a name. This happens before
/// [`super::member_names`] makes the name safe, so `..\`, `C:\`, `\\server`
/// and a leading `\` go through the same rules as their `/` forms. A `\` in a
/// name written elsewhere (Unix, macOS) stays a character of the name.
pub fn zip_member_name<R: std::io::Read>(
    file: &zip::read::ZipFile<'_, R>,
    code_page: CodePage,
) -> ZipName {
    let mut name = decoded_member_name(file, code_page);
    if backslash_separates(file.system()) {
        slashes_for_backslashes(&mut name.name);
    }
    name
}

fn decoded_member_name<R: std::io::Read>(
    file: &zip::read::ZipFile<'_, R>,
    code_page: CodePage,
) -> ZipName {
    let raw = file.name_raw();
    let flagged = file.flags().as_u16() & UTF8_FLAG != 0;
    if flagged || std::str::from_utf8(raw).is_ok() {
        return ZipName {
            name: raw.to_vec(),
            decoded_from: None,
        };
    }
    match code_page.decode(raw) {
        Some(text) => ZipName {
            name: text.into_bytes(),
            decoded_from: Some(raw.to_vec()),
        },
        None => ZipName {
            name: raw.to_vec(),
            decoded_from: None,
        },
    }
}

/// Whether `\` separates folders in the names of a member made on `system`
/// (the host of its "version made by"): MS-DOS and Windows on FAT (0), OS/2
/// HPFS (6), Windows NTFS (10, and 11, which Info-ZIP's own tools write for
/// NTFS), VFAT (14). These systems allow no `\` in a name, and 7-Zip,
/// Windows Explorer and Info-ZIP `unzip` read it as a separator there too.
/// Elsewhere (Unix, macOS and the rest) `\` is a character of the name.
pub(crate) fn backslash_separates(system: zip::System) -> bool {
    matches!(
        system,
        zip::System::Dos
            | zip::System::Os2
            | zip::System::WindowsNTFS
            | zip::System::MVS
            | zip::System::VFAT
    )
}

/// Whether the member is a folder: its stored name ends in `/`, or in a `\`
/// where that separates ([`backslash_separates`]) or its mode says so. A file
/// made on Unix may have a name that ends in `\` (7-Zip and Info-ZIP `unzip`
/// give a file then, too; the `zip` crate takes it for a folder).
pub fn zip_member_is_dir<R: std::io::Read>(file: &zip::read::ZipFile<'_, R>) -> bool {
    file.is_dir()
        && (file.name_raw().ends_with(b"/")
            || backslash_separates(file.system())
            || file
                .unix_mode()
                .is_some_and(|mode| mode & S_IFMT == S_IFDIR))
}

/// Every `\` of `name` as `/`. The name is UTF-8 or bytes of a single-byte
/// code page (see [`zip_member_name`]), so a `\` byte is never part of
/// another character.
fn slashes_for_backslashes(name: &mut [u8]) {
    for byte in name {
        if *byte == b'\\' {
            *byte = b'/';
        }
    }
}

/// A ZIP member's name ([`zip_member_name`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipName {
    /// The name members are placed by: UTF-8, but for a flagged name that is
    /// not, or one the code page cannot decode.
    pub name: Vec<u8>,
    /// The stored bytes, when `name` was decoded from them with a code page.
    pub decoded_from: Option<Vec<u8>>,
}

impl ZipName {
    /// Records the stored name in `member` ("Name in archive" of its
    /// properties) when the name was decoded.
    fn describe(&self, member: &mut Member) {
        if let Some(raw) = &self.decoded_from {
            member.stored_name = Some(Arc::from(super::member_names::display_raw(raw)));
        }
    }
}

impl ArchiveFormat for ZipFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/zip")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("ZIP archive"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".zip"])
    }

    /// By the signature at the start, or the archive after the program of a
    /// self-extracting archive. Not the last volume of a spanned archive
    /// ([`super::SpannedZipFormat`]).
    fn detect(&self, probe: &Probe<'_>) -> bool {
        (has_zip_magic(probe.magic) || probe.sfx == Some(super::sfx::Payload::Zip))
            && probe.volumes != Some(super::volumes::VolumeKind::ZipSpanned)
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut reader = input
            .into_reader()
            .ok_or_else(|| builder.invalid(crate::n_!("ZIP archives are read through a reader")))?;
        builder.check_cancelled()?;
        let declared = zip_preflight(&mut reader, builder.config().max_entries)
            .map_err(|e| builder.parse_error(e))?;
        let mut zip = zip::ZipArchive::new(reader).map_err(|e| builder.invalid(&e.to_string()))?;
        if zip.len() as u64 != declared {
            return Err(builder.invalid(crate::n_!("duplicate or inconsistent ZIP entries")));
        }
        let mut state = ZipState::default();
        let code_page = builder.config().zip_code_page();
        for i in 0..zip.len() {
            builder.check_cancelled()?;
            // Raw: the metadata only, also of encrypted members (no password needed).
            let file = zip
                .by_index_raw(i)
                .map_err(|e| builder.invalid(&e.to_string()))?;
            let mode = file.unix_mode();
            let file_type = mode.map_or(0, |mode| mode & S_IFMT);
            let size = file.size();
            let compressed = file.compressed_size();
            let comment = (!file.comment().is_empty()).then(|| Arc::from(file.comment()));
            let modified = zip_item_modified(&file);
            // Devices, FIFOs, sockets and unknown file types (as Unpack sees
            // them): listed, never read.
            if !matches!(file_type, 0 | S_IFREG | S_IFDIR | S_IFLNK) {
                let mut member = Member {
                    mode,
                    special: Some(
                        mode.and_then(|mode| SpecialFile::from_mode(mode, None))
                            .unwrap_or(SpecialFile::Other),
                    ),
                    stored_size: Some(compressed),
                    comment,
                    modified,
                    ..Member::file(size)
                };
                let name = zip_member_name(&file, code_page);
                drop(file);
                name.describe(&mut member);
                builder.add(&name.name, member, compressed)?;
                continue;
            }
            if file_type == S_IFLNK && !zip_member_is_dir(&file) {
                // The target is the member's data: read at most
                // `MAX_LINK_TARGET_BYTES` of it, and only of a member that
                // needs no password; otherwise it stays unknown.
                let readable = !file.encrypted()
                    && matches!(
                        file.compression(),
                        zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
                    )
                    && size <= MAX_LINK_TARGET_BYTES as u64;
                let name = zip_member_name(&file, code_page);
                drop(file);
                let target = if readable {
                    link_target_data(&mut zip, i).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let mut member = Member {
                    mode: mode.map(|mode| mode & 0o7777 | S_IFLNK),
                    link_target: Some(builder.link_target(&target)),
                    stored_size: Some(compressed),
                    comment,
                    modified,
                    ..Member::file(size)
                };
                name.describe(&mut member);
                builder.add(&name.name, member, compressed)?;
                continue;
            }
            let mut member = if zip_member_is_dir(&file) {
                Member {
                    mode: mode.map(|mode| mode & 0o7777 | S_IFDIR),
                    comment,
                    modified,
                    ..Member::directory()
                }
            } else {
                // For AES members, the method inside the encryption.
                let method = match file.compression() {
                    zip::CompressionMethod::Stored => STORED,
                    zip::CompressionMethod::Deflated => DEFLATE,
                    _ => {
                        return Err(
                            builder.invalid(crate::n_!("unsupported ZIP compression method"))
                        );
                    }
                };
                let encrypted = file.encrypted();
                let aes = aes_vendor_version(&file);
                // Encryption adds a header (and AES an authentication code).
                if method == STORED
                    && (encrypted && size > compressed || !encrypted && size != compressed)
                {
                    return Err(builder.invalid(crate::n_!("invalid stored ZIP member size")));
                }
                let offset = file
                    .data_start()
                    .ok_or_else(|| builder.invalid(crate::n_!("ZIP member has no data offset")))?;
                if encrypted && state.encrypted.insert(offset, i).is_some() {
                    return Err(
                        builder.invalid(crate::n_!("duplicate or inconsistent ZIP entries"))
                    );
                }
                Member {
                    offset,
                    stored_size: Some(compressed),
                    method: Some(builder.intern(method)),
                    // AE-2 stores no CRC (the authentication code protects the data).
                    crc32: (aes != Some(2)).then(|| file.crc32()),
                    encrypted: Some(encrypted),
                    mode: mode.map(|mode| mode & 0o7777 | S_IFREG),
                    comment,
                    modified,
                    ..Member::file(size)
                }
            };
            let name = zip_member_name(&file, code_page);
            drop(file);
            name.describe(&mut member);
            builder.add(&name.name, member, compressed)?;
        }
        builder.set_state(Arc::new(state));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        // The archive VFS never opens links or special files; refuse them here
        // too (they keep no data offset).
        if member.link_target.is_some() {
            return Err(io::Error::other(crate::i18n::gettext(
                "links inside archives are not followed",
            )));
        }
        if member.special.is_some() {
            return Err(io::Error::other(crate::i18n::gettext(
                "special files inside archives are not read",
            )));
        }
        let mut input = input
            .into_reader()
            .ok_or_else(|| io::Error::other("ZIP archives are read through a reader"))?;
        if member.encrypted == Some(true) {
            let password = context
                .password
                .ok_or_else(|| context.password_error(false))?;
            let index = context
                .state
                .and_then(|state| state.downcast_ref::<ZipState>())
                .and_then(|state| state.encrypted.get(&member.offset).copied())
                .ok_or_else(|| io::Error::other("ZIP member index is missing"))?;
            return decrypting_reader(
                input,
                index,
                password.clone(),
                context.cancel.clone(),
                context.password_error(true),
            );
        }
        let compressed = member
            .stored_size
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ZIP member size"))?;
        input.seek(SeekFrom::Start(member.offset))?;
        let limited = input.take(compressed);
        match member.method.as_deref() {
            Some(STORED) => Ok(Box::new(limited)),
            Some(DEFLATE) => Ok(Box::new(flate2::read::DeflateDecoder::new(limited))),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::gettext("unsupported ZIP compression method"),
            )),
        }
    }

    fn traits(&self) -> FsTraits {
        archive_traits(PermissionModel::Posix, Duration::from_secs(2))
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            keys::COMPRESSED_SIZE,
            keys::METHOD,
            keys::CRC32,
            keys::ENCRYPTED,
            keys::COMMENT,
            standard_keys::UNIX_MODE,
        ])
    }

    fn encrypted_message(&self, _: Option<&(dyn Any + Send + Sync)>) -> Option<Cow<'static, str>> {
        None
    }
}

/// One message of the decrypting worker.
enum Chunk {
    Data(Vec<u8>),
    /// All data was read and checked (CRC-32 or authentication code).
    End,
    Failed(io::Error),
}

const CHUNK_BYTES: usize = 64 * 1024;

/// Decrypts member `index` of the ZIP archive `input` with `password` on a worker
/// thread (the `zip` crate's reader borrows its archive, so it cannot be returned).
/// Fails at once when the password check value refuses the password (with `wrong`).
/// Every chunk is held back until the next one was read, so the last one is only
/// passed on once the crate has checked the CRC or authentication code at the end.
/// The worker stops when the reader is dropped or `cancel` is cancelled; the password
/// is dropped (and zeroed) as soon as the member is opened.
fn decrypting_reader(
    input: Box<dyn crate::vfs::ReadSeek + Send>,
    index: usize,
    password: Password,
    cancel: CancelToken,
    wrong: io::Error,
) -> io::Result<Box<dyn Read + Send>> {
    let (opened_tx, opened_rx) = mpsc::sync_channel::<io::Result<()>>(1);
    let (tx, rx) = mpsc::sync_channel::<Chunk>(4);
    std::thread::Builder::new()
        .name("zip-decrypt".into())
        .spawn(move || {
            let mut zip = match zip::ZipArchive::new(input) {
                Ok(zip) => zip,
                Err(error) => {
                    let _ = opened_tx.send(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        error.to_string(),
                    )));
                    return;
                }
            };
            let opened = zip.by_index_decrypt(index, password.as_bytes());
            drop(password);
            let mut file = match opened {
                Ok(file) => file,
                Err(zip::result::ZipError::InvalidPassword) => {
                    let _ = opened_tx.send(Err(wrong));
                    return;
                }
                Err(error) => {
                    let _ = opened_tx.send(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        error.to_string(),
                    )));
                    return;
                }
            };
            if opened_tx.send(Ok(())).is_err() {
                return;
            }
            let mut pending: Option<Vec<u8>> = None;
            loop {
                if cancel.is_cancelled() {
                    return;
                }
                let mut buffer = vec![0; CHUNK_BYTES];
                match file.read(&mut buffer) {
                    Ok(0) => {
                        if let Some(last) = pending.take()
                            && tx.send(Chunk::Data(last)).is_err()
                        {
                            return;
                        }
                        let _ = tx.send(Chunk::End);
                        return;
                    }
                    Ok(read) => {
                        buffer.truncate(read);
                        if let Some(previous) = pending.replace(buffer)
                            && tx.send(Chunk::Data(previous)).is_err()
                        {
                            return;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        let _ = tx.send(Chunk::Failed(error));
                        return;
                    }
                }
            }
        })?;
    match opened_rx.recv() {
        Ok(Ok(())) => Ok(Box::new(ChunkReader {
            chunks: rx,
            current: Vec::new(),
            position: 0,
            ended: false,
        })),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(io::Error::other("ZIP decryption stopped")),
    }
}

/// The reading end of [`decrypting_reader`].
struct ChunkReader {
    chunks: mpsc::Receiver<Chunk>,
    current: Vec<u8>,
    position: usize,
    ended: bool,
}

impl Read for ChunkReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.position >= self.current.len() {
            if self.ended || buf.is_empty() {
                return Ok(0);
            }
            match self.chunks.recv() {
                Ok(Chunk::Data(data)) => {
                    self.current = data;
                    self.position = 0;
                }
                Ok(Chunk::End) => self.ended = true,
                Ok(Chunk::Failed(error)) => return Err(error),
                Err(_) => return Err(io::Error::other("ZIP decryption stopped")),
            }
        }
        let count = buf.len().min(self.current.len() - self.position);
        buf[..count].copy_from_slice(&self.current[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

/// Checks the end-of-central-directory records before the `zip` crate reads the
/// directory: a single disk, a consistent entry count within `max_entries` and a
/// directory of at most 256 MiB inside the file. Returns the declared entry count.
fn zip_preflight(reader: &mut (dyn ReadSeek + Send), max_entries: usize) -> io::Result<u64> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            crate::i18n::gettext("invalid or oversized ZIP directory"),
        )
    };
    let size = reader.seek(SeekFrom::End(0))?;
    let tail_len = size.min(65_557) as usize;
    reader.seek(SeekFrom::Start(size - tail_len as u64))?;
    let mut tail = vec![0; tail_len];
    reader.read_exact(&mut tail)?;
    let position = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            tail[i..].starts_with(b"PK\x05\x06")
                && i + 22 + u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as usize == tail.len()
        })
        .ok_or_else(bad)?;
    let end = &tail[position..];
    let u16_at = |n: usize| {
        end.get(n..n + 2)
            .and_then(|field| <[u8; 2]>::try_from(field).ok())
            .map(u16::from_le_bytes)
            .ok_or_else(bad)
    };
    let u32_at = |n: usize| {
        end.get(n..n + 4)
            .and_then(|field| <[u8; 4]>::try_from(field).ok())
            .map(u32::from_le_bytes)
            .ok_or_else(bad)
    };
    if u16_at(4)? != 0 || u16_at(6)? != 0 || u16_at(8)? != u16_at(10)? {
        return Err(bad());
    }
    let mut count = u64::from(u16_at(10)?);
    let mut directory_size = u64::from(u32_at(12)?);
    if count == u64::from(u16::MAX)
        || directory_size == u64::from(u32::MAX)
        || u32_at(16)? == u32::MAX
    {
        let eocd = size - tail_len as u64 + position as u64;
        if eocd < 20 {
            return Err(bad());
        }
        reader.seek(SeekFrom::Start(eocd - 20))?;
        let mut locator = [0; 20];
        reader.read_exact(&mut locator)?;
        if &locator[..4] != b"PK\x06\x07"
            || locator[4..8] != [0; 4]
            || locator[16..20] != [1, 0, 0, 0]
        {
            return Err(bad());
        }
        let offset = locator
            .get(8..16)
            .and_then(|field| <[u8; 8]>::try_from(field).ok())
            .map(u64::from_le_bytes)
            .ok_or_else(bad)?;
        if offset.checked_add(56).is_none_or(|end| end > eocd - 20) {
            return Err(bad());
        }
        reader.seek(SeekFrom::Start(offset))?;
        let mut record = [0; 56];
        reader.read_exact(&mut record)?;
        if &record[..4] != b"PK\x06\x06" || record[16..24] != [0; 8] {
            return Err(bad());
        }
        let u64_at = |n: usize| {
            record
                .get(n..n + 8)
                .and_then(|field| <[u8; 8]>::try_from(field).ok())
                .map(u64::from_le_bytes)
                .ok_or_else(bad)
        };
        let disk_count = u64_at(24)?;
        count = u64_at(32)?;
        directory_size = u64_at(40)?;
        if disk_count != count {
            return Err(bad());
        }
    }
    if count > max_entries as u64 || directory_size > 256 * 1024 * 1024 || directory_size > size {
        return Err(bad());
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(count)
}
