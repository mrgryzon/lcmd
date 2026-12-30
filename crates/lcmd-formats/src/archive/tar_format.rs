//! TAR archives (plain or compressed with gzip, bzip2, xz or zstd) and single
//! compressed files (`.gz`, `.bz2`, `.xz`, `.zst`), shown as an archive with one member.
use std::borrow::Cow;
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use crate::VfsError;
use crate::n_;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::rar;
use crate::tar_headers::WithoutSparseMaps;
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};
use crate::vfs::{CancelToken, ReadSeek};

use super::streams::Streams;
use super::zip_format::has_zip_magic;
use super::{
    ArchiveFormat, ArchiveInput, DeviceNumber, IndexBuilder, Member, OpenContext, Owner, Probe,
    SpecialFile, Suffixes, archive_traits, keys, property_descriptors,
};

/// Name suffixes that mark a compressed file as a TAR archive (any codec: a
/// mislabelled `.tar.gz` that is really bzip2 is still read as TAR).
const COMPRESSED_TAR_SUFFIXES: &[&str] = &[
    ".tar.gz",
    ".tgz",
    ".tar.bz2",
    ".tbz2",
    ".tbz",
    ".tar.xz",
    ".txz",
    ".tar.zst",
    ".tar.zstd",
    ".tzst",
];

/// A compression wrapped around a TAR archive or a single file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    None,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl Codec {
    /// The codecs that compress, in detection order.
    pub const COMPRESSED: [Self; 4] = [Self::Gzip, Self::Bzip2, Self::Xz, Self::Zstd];

    /// The signature compressed data starts with.
    pub fn magic(self) -> &'static [u8] {
        match self {
            Self::None => &[],
            Self::Gzip => &[0x1f, 0x8b],
            Self::Bzip2 => b"BZh",
            Self::Xz => &[0xfd, b'7', b'z', b'X', b'Z', 0],
            Self::Zstd => &[0x28, 0xb5, 0x2f, 0xfd],
        }
    }

    /// The method name reported as `archive.method`.
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "stored",
            Self::Gzip => "gzip",
            Self::Bzip2 => "bzip2",
            Self::Xz => "xz",
            Self::Zstd => "zstd",
        }
    }

    pub(super) fn matches(self, magic: &[u8]) -> bool {
        self != Self::None && magic.starts_with(self.magic())
    }

    /// The contents of the compressed file `reader`: of all its streams, one
    /// after the other ([`super::streams`]).
    pub fn decoder(self, reader: Box<dyn ReadSeek + Send>) -> io::Result<Box<dyn Read + Send>> {
        Ok(match self {
            Self::None => reader,
            codec => Box::new(Streams::new(codec, reader, None)?),
        })
    }

    /// [`Self::decoder`] for data that is unpacked without being asked for:
    /// data needing a decoder of more than `memory` bytes (and a Zstandard
    /// window above 128 MiB) fails the read ([`super::is_memory_limit`]).
    pub fn decoder_within(
        self,
        reader: Box<dyn ReadSeek + Send>,
        memory: u64,
    ) -> io::Result<Box<dyn Read + Send>> {
        Ok(match self {
            Self::None => reader,
            codec => Box::new(Streams::new(codec, reader, Some(memory))?),
        })
    }
}

/// Whether the content starts with a signature one of the built-in formats claims.
/// Bytes of a TAR block (header or data).
const BLOCK: usize = 512;
/// Where the header checksum field lies in a header block, and its length.
const CHECKSUM_AT: usize = 148;
const CHECKSUM_LEN: usize = 8;

/// Whether a file of `size` bytes whose first bytes are `head` (up to
/// [`super::HEAD_BYTES`]) is a plain TAR archive: its first block is a header
/// with a valid checksum (v7, ustar, GNU and PAX archives alike; the `tar`
/// crate writes PAX extension headers without a name),
/// or it is an empty archive, at least the two zero blocks that end one and
/// nothing but zeros in `head`. Other formats are detected before plain TAR,
/// so an empty archive is only claimed when nothing more specific did.
fn looks_like_tar(head: &[u8], size: u64) -> bool {
    match head.get(..BLOCK) {
        Some(header) if header.iter().any(|&b| b != 0) => has_valid_checksum(header),
        Some(_) => {
            size >= 2 * BLOCK as u64 && head.len() >= 2 * BLOCK && head.iter().all(|&b| b == 0)
        }
        None => false,
    }
}

/// Whether the 512-byte TAR header `header` holds the checksum of its bytes
/// (the checksum field counted as spaces): octal digits after optional
/// spaces, ended by NUL or space. The sum is of unsigned bytes; old tars that
/// summed signed bytes are accepted too.
fn has_valid_checksum(header: &[u8]) -> bool {
    let Some(field) = header.get(CHECKSUM_AT..CHECKSUM_AT + CHECKSUM_LEN) else {
        return false;
    };
    let digits = field
        .iter()
        .skip_while(|&&b| b == b' ')
        .take_while(|b| (b'0'..=b'7').contains(*b));
    let mut stored = 0_i64;
    let mut count = 0;
    for &digit in digits {
        stored = stored * 8 + i64::from(digit - b'0');
        count += 1;
    }
    let leading = field.iter().take_while(|&&b| b == b' ').count();
    if count == 0
        || field[leading + count..]
            .iter()
            .any(|&b| b != 0 && b != b' ')
    {
        return false;
    }
    let (mut unsigned, mut signed) = (0_i64, 0_i64);
    for (at, &byte) in header.iter().enumerate().take(BLOCK) {
        let byte = if (CHECKSUM_AT..CHECKSUM_AT + CHECKSUM_LEN).contains(&at) {
            b' '
        } else {
            byte
        };
        unsigned += i64::from(byte);
        signed += i64::from(byte.cast_signed());
    }
    stored == unsigned || stored == signed
}

fn has_known_magic(magic: &[u8]) -> bool {
    rar::has_rar_magic(magic)
        || has_zip_magic(magic)
        || Codec::COMPRESSED.iter().any(|codec| codec.matches(magic))
}

/// Fails with `InvalidData` once more than `remaining` bytes are produced, and stops
/// when cancelled.
pub(super) struct Bounded {
    pub(super) inner: Box<dyn Read + Send>,
    pub(super) remaining: u64,
    pub(super) cancel: CancelToken,
}

impl Read for Bounded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other(crate::i18n::gettext(
                "archive indexing cancelled",
            )));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut extra = [0];
            return if self.inner.read(&mut extra)? == 0 {
                Ok(0)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    crate::i18n::gettext("decompression limit exceeded"),
                ))
            };
        }
        let len = buf
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..len])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn bounded_decoder(
    reader: Box<dyn ReadSeek + Send>,
    codec: Codec,
    builder: &IndexBuilder<'_>,
) -> Result<Box<dyn Read + Send>, VfsError> {
    let inner = codec
        .decoder(reader)
        .map_err(|e| VfsError::from_io(&"archive", e))?;
    Ok(Box::new(Bounded {
        inner,
        remaining: builder.output_limit(),
        cancel: builder.cancel().clone(),
    }))
}

fn reader_only(input: ArchiveInput<'_>) -> io::Result<Box<dyn ReadSeek + Send>> {
    input
        .into_reader()
        .ok_or_else(|| io::Error::other("this format is read through a reader"))
}

/// The special file a TAR entry of type `kind` (not a file, folder or
/// symbolic link) is listed as, and the Unix file type bits of its mode.
fn special_type(kind: tar::EntryType, header: &tar::Header) -> (SpecialFile, u32) {
    let device = || {
        let major = header.device_major().ok().flatten()?;
        let minor = header.device_minor().ok().flatten()?;
        Some(DeviceNumber { major, minor })
    };
    if kind.is_hard_link() {
        (SpecialFile::HardLink, 0)
    } else if kind.is_character_special() {
        (SpecialFile::CharDevice(device()), 0o020_000)
    } else if kind.is_block_special() {
        (SpecialFile::BlockDevice(device()), 0o060_000)
    } else if kind.is_fifo() {
        (SpecialFile::Fifo, 0o010_000)
    } else {
        (SpecialFile::Other, 0)
    }
}

/// TAR archives, plain (`archive/tar`) or compressed (`archive/tar.gz`,
/// `archive/tar.bz2`, `archive/tar.xz`, `archive/tar.zst`). Compressed TAR is
/// recognised by the codec's signature and a TAR name (`.tar.gz`, `.tgz`, …); plain
/// TAR is detected last, for files without a known signature that are not named
/// `.zip` and start with a TAR header with a valid checksum, or with at least two
/// zero blocks (an empty archive). Symbolic links are listed with their target, hard
/// links, devices, FIFOs and entries of unknown types as special files; none of them
/// is ever read. Unix modes,
/// numeric owners and owner names come from the ustar/GNU header (PAX overrides of
/// owners are not applied) and modification times come from the header.
#[derive(Clone, Copy, Debug)]
pub struct TarFormat {
    codec: Codec,
}

impl TarFormat {
    pub fn new(codec: Codec) -> Self {
        Self { codec }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }
}

impl ArchiveFormat for TarFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static(match self.codec {
            Codec::None => "archive/tar",
            Codec::Gzip => "archive/tar.gz",
            Codec::Bzip2 => "archive/tar.bz2",
            Codec::Xz => "archive/tar.xz",
            Codec::Zstd => "archive/tar.zst",
        })
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self.codec {
            Codec::None => n_!("TAR archive"),
            Codec::Gzip => n_!("Gzip-compressed TAR archive"),
            Codec::Bzip2 => n_!("Bzip2-compressed TAR archive"),
            Codec::Xz => n_!("XZ-compressed TAR archive"),
            Codec::Zstd => n_!("Zstandard-compressed TAR archive"),
        })
    }

    fn suffixes(&self) -> Suffixes<'_> {
        match self.codec {
            Codec::None => Suffixes::Static(&[".tar"]),
            Codec::Gzip => Suffixes::Static(&[".tar.gz", ".tgz"]),
            Codec::Bzip2 => Suffixes::Static(&[".tar.bz2", ".tbz2", ".tbz"]),
            Codec::Xz => Suffixes::Static(&[".tar.xz", ".txz"]),
            Codec::Zstd => Suffixes::Static(&[".tar.zst", ".tar.zstd", ".tzst"]),
        }
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        match self.codec {
            Codec::None => {
                !has_known_magic(probe.magic)
                    && !probe.has_suffix(".zip")
                    && looks_like_tar(probe.head, probe.size)
            }
            codec => {
                codec.matches(probe.magic)
                    && COMPRESSED_TAR_SUFFIXES
                        .iter()
                        .any(|suffix| probe.has_suffix(suffix))
            }
        }
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let reader = reader_only(input).map_err(|e| builder.read_error(e))?;
        let decoder = bounded_decoder(reader, self.codec, builder)?;
        let decoder = WithoutSparseMaps::new(decoder);
        // `open_member` reads the stream as it is.
        let left_out = decoder.left_out();
        let mut tar = tar::Archive::new(decoder);
        let entries = tar.entries().map_err(|e| builder.parse_error(e))?.raw(true);
        let compressed = builder.archive_size();
        let max_entries = builder.config().max_entries;
        // A member stored again under its name replaces the earlier copy, as
        // `tar` extracts the last one.
        builder.replace_same_names();
        let mut extensions = crate::tar_headers::Extensions::default();
        for (i, result) in entries.enumerate() {
            builder.check_cancelled()?;
            if i >= max_entries {
                return Err(builder.invalid(crate::n_!("archive entry limit exceeded")));
            }
            let mut entry = result.map_err(|e| builder.read_error(e))?;
            if extensions
                .absorb(&mut entry)
                .map_err(|e| builder.parse_error(e))?
            {
                continue;
            }
            let header = entry.header();
            let kind = header.entry_type();
            let size = entry.size();
            let resolved = extensions
                .resolve(&entry)
                .map_err(|e| builder.invalid(&e.to_string()))?;
            let name = resolved.path;
            // Checked before the member's data is skipped: the members of a TAR
            // share one compression stream, so the sum may not exceed the ratio
            // to the archive size either (`check_sizes` checks both).
            builder.check_sizes(size, builder.total().saturating_add(size), compressed)?;
            let mut non_empty = |value: Option<&str>| {
                value
                    .filter(|value| !value.is_empty())
                    .map(|value| builder.intern(value))
            };
            let owner = Owner {
                uid: header.uid().ok(),
                gid: header.gid().ok(),
                user: non_empty(header.username().ok().flatten()),
                group: non_empty(header.groupname().ok().flatten()),
            };
            let modified = header
                .mtime()
                .ok()
                .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds));
            let permissions = header.mode().ok().map(|mode| mode & 0o7777);
            let member = if kind.is_dir() {
                Member {
                    mode: permissions.map(|mode| mode | 0o040_000),
                    owner: builder.owner(owner),
                    modified,
                    ..Member::directory()
                }
            } else if kind.is_file() {
                Member {
                    offset: entry.raw_file_position() + left_out.get(),
                    mode: permissions.map(|mode| mode | 0o100_000),
                    owner: builder.owner(owner),
                    modified,
                    ..Member::file(size)
                }
            } else if kind.is_symlink() {
                // The target was read with the extension headers (GNU long
                // link, PAX `linkpath`: at most `MAX_HEADER_BYTES`) or comes
                // from the 100-byte header field.
                let target = builder.link_target(resolved.link.as_deref().unwrap_or_default());
                Member {
                    mode: permissions.map(|mode| mode | 0o120_000),
                    owner: builder.owner(owner),
                    modified,
                    link_target: Some(target),
                    ..Member::file(size)
                }
            } else if let Some(file) = kind
                .is_hard_link()
                .then(|| builder.hard_link_member(resolved.link.as_deref().unwrap_or_default()))
                .flatten()
            {
                // A hard link to a regular file stored before it: opened and
                // copied as that file (Unpack writes it as a copy too). Its
                // data is counted again against the limits.
                Member {
                    mode: permissions.map(|mode| mode | 0o100_000),
                    owner: builder.owner(owner),
                    modified,
                    stored_name: None,
                    ..file
                }
            } else {
                // Hard links to anything else (a member not stored before it,
                // outside the archive, a folder or a link), devices, FIFOs and
                // unknown types: listed, never read (no offset is kept).
                let (special, type_bits) = special_type(kind, header);
                // The name a hard link stands for, for display only.
                let hard_link_target = kind
                    .is_hard_link()
                    .then(|| builder.link_target(resolved.link.as_deref().unwrap_or_default()))
                    .filter(|target| !target.is_empty());
                Member {
                    hard_link_target,
                    mode: permissions.map(|mode| mode | type_bits),
                    owner: builder.owner(owner),
                    modified,
                    special: Some(special),
                    ..Member::file(size)
                }
            };
            builder.add(&name, member, compressed)?;
        }
        extensions
            .finish()
            .map_err(|e| builder.invalid(&e.to_string()))
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        // The archive VFS never opens links or special files; refuse them here
        // too, as their offset does not point at any data of theirs.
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
        let mut stream = self.codec.decoder(reader_only(input)?)?;
        let mut remaining = member.offset;
        let mut buffer = [0; 8192];
        while remaining > 0 {
            if context.cancel.is_cancelled() {
                return Err(io::Error::other(crate::i18n::gettext(
                    "archive read cancelled",
                )));
            }
            let len = usize::try_from(remaining)
                .unwrap_or(buffer.len())
                .min(buffer.len());
            let n = stream.read(&mut buffer[..len])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated archive",
                ));
            }
            remaining -= n as u64;
        }
        Ok(stream)
    }

    fn traits(&self) -> FsTraits {
        archive_traits(PermissionModel::Posix, Duration::from_secs(1))
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            standard_keys::UNIX_MODE,
            standard_keys::UNIX_UID,
            standard_keys::UNIX_GID,
            keys::USER,
            keys::GROUP,
        ])
    }
}

/// The compression of the file `name` that starts with `head` when it is one
/// compressed file: not a compressed TAR archive (by its name) and nothing
/// else.
#[must_use]
pub fn single_compressed(name: &str, head: &[u8]) -> Option<Codec> {
    let name = name.to_ascii_lowercase();
    Codec::COMPRESSED
        .into_iter()
        .find(|codec| codec.matches(head))
        .filter(|_| {
            !COMPRESSED_TAR_SUFFIXES
                .iter()
                .any(|suffix| name.ends_with(suffix))
        })
}

/// A single compressed file (`archive/gz`, `archive/bz2`, `archive/xz`,
/// `archive/zst`), recognised by the codec's signature when the name is not a TAR
/// name. Its one member is named after the file without the last extension; its size
/// is known only after decompressing it once (bounded by the limits).
#[derive(Clone, Copy, Debug)]
pub struct CompressedFormat {
    codec: Codec,
}

impl CompressedFormat {
    pub fn new(codec: Codec) -> Self {
        Self { codec }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }
}

impl ArchiveFormat for CompressedFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static(match self.codec {
            Codec::None => "archive/raw",
            Codec::Gzip => "archive/gz",
            Codec::Bzip2 => "archive/bz2",
            Codec::Xz => "archive/xz",
            Codec::Zstd => "archive/zst",
        })
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self.codec {
            Codec::None => n_!("Uncompressed file"),
            Codec::Gzip => n_!("Gzip-compressed file"),
            Codec::Bzip2 => n_!("Bzip2-compressed file"),
            Codec::Xz => n_!("XZ-compressed file"),
            Codec::Zstd => n_!("Zstandard-compressed file"),
        })
    }

    fn suffixes(&self) -> Suffixes<'_> {
        match self.codec {
            Codec::None => Suffixes::Static(&[]),
            Codec::Gzip => Suffixes::Static(&[".gz"]),
            Codec::Bzip2 => Suffixes::Static(&[".bz2"]),
            Codec::Xz => Suffixes::Static(&[".xz"]),
            Codec::Zstd => Suffixes::Static(&[".zst", ".zstd"]),
        }
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        self.codec.matches(probe.magic)
            && !COMPRESSED_TAR_SUFFIXES
                .iter()
                .any(|suffix| probe.has_suffix(suffix))
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        if builder.config().max_entries == 0 {
            return Err(builder.invalid(crate::n_!("archive entry limit exceeded")));
        }
        let reader = reader_only(input).map_err(|e| builder.read_error(e))?;
        let mut decoder = bounded_decoder(reader, self.codec, builder)?;
        let size = builder.archive_size();
        let mut count = 0u64;
        let mut buf = vec![0u8; 65536];
        loop {
            builder.check_cancelled()?;
            let n = decoder.read(&mut buf).map_err(|e| builder.read_error(e))?;
            if n == 0 {
                break;
            }
            count = count.saturating_add(n as u64);
            builder.check_sizes(count, count, size)?;
        }
        let original = builder.container_name();
        let name = original
            .rsplit_once('.')
            .map_or(original.as_str(), |(stem, _)| stem);
        let member = Member {
            stored_size: Some(size),
            method: Some(builder.intern(self.codec.name())),
            ..Member::file(count)
        };
        builder.add(name.as_bytes(), member, size)
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        _member: &Member,
        _context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        self.codec.decoder(reader_only(input)?)
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[keys::COMPRESSED_SIZE, keys::METHOD])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn header(mut tune: impl FnMut(&mut tar::Header)) -> Vec<u8> {
        header_of(tar::Header::new_ustar(), &mut tune)
    }

    fn header_of(mut header: tar::Header, tune: &mut dyn FnMut(&mut tar::Header)) -> Vec<u8> {
        header.set_path("readme.txt").unwrap();
        header.set_size(5);
        header.set_mode(0o644);
        tune(&mut header);
        header.set_cksum();
        header.as_bytes().to_vec()
    }

    #[test]
    fn headers_with_their_checksum_are_tar() {
        for bytes in [
            header(|_| {}),
            header_of(tar::Header::new_gnu(), &mut |_| {}),
            header_of(tar::Header::new_old(), &mut |_| {}),
        ] {
            assert!(has_valid_checksum(&bytes));
            assert!(looks_like_tar(&bytes, 512));
        }
    }

    #[test]
    fn checksum_fields_are_parsed_strictly() {
        let good = header(|_| {});
        let stored = |bytes: &mut Vec<u8>, field: &[u8; 8]| {
            bytes[CHECKSUM_AT..CHECKSUM_AT + CHECKSUM_LEN].copy_from_slice(field);
        };
        let sum: u32 = good
            .iter()
            .enumerate()
            .map(|(at, &b)| {
                if (CHECKSUM_AT..CHECKSUM_AT + CHECKSUM_LEN).contains(&at) {
                    u32::from(b' ')
                } else {
                    u32::from(b)
                }
            })
            .sum();
        // Leading spaces and a space after the digits (old tars) are fine.
        let mut spaced = good.clone();
        let text = format!(" {sum:05o} \0");
        stored(&mut spaced, text.as_bytes().try_into().unwrap());
        assert!(has_valid_checksum(&spaced));
        // No digits, a digit that is not octal, garbage after the digits.
        for field in [b"        ", b"0001x8\0 ", b"00012\0x "] {
            let mut bad = good.clone();
            stored(&mut bad, field);
            assert!(!has_valid_checksum(&bad), "{field:?}");
        }
        // The signed sum of old tars (a byte with the high bit set).
        let mut signed = good.clone();
        signed[100] = 0xFF;
        let total: i64 = signed
            .iter()
            .enumerate()
            .map(|(at, &b)| {
                if (CHECKSUM_AT..CHECKSUM_AT + CHECKSUM_LEN).contains(&at) {
                    i64::from(b' ')
                } else {
                    i64::from(b.cast_signed())
                }
            })
            .sum();
        let text = format!("{total:06o}\0 ");
        stored(&mut signed, text.as_bytes().try_into().unwrap());
        assert!(has_valid_checksum(&signed));
    }

    #[test]
    fn zero_blocks_are_an_empty_archive_only_when_all_zero() {
        assert!(looks_like_tar(&[0; 1024], 1024));
        assert!(looks_like_tar(&[0; 2048], 10_240));
        assert!(!looks_like_tar(&[0; 512], 512));
        let mut head = [0; 2048];
        head[1080] = 0x53;
        assert!(!looks_like_tar(&head, 1 << 20));
        assert!(!looks_like_tar(&[], 0));
    }

    proptest! {
        /// Any head and size: no panic, and a head whose first block is not
        /// all zeros is TAR only with a valid checksum.
        #[test]
        fn detection_never_panics(
            head in proptest::collection::vec(any::<u8>(), 0..2048),
            size in any::<u64>(),
        ) {
            let found = looks_like_tar(&head, size);
            if head.len() >= BLOCK && head[..BLOCK].iter().any(|&b| b != 0) {
                prop_assert_eq!(found, has_valid_checksum(&head[..BLOCK]));
            }
        }

        /// A header the `tar` crate writes is detected whatever its fields.
        #[test]
        fn written_headers_are_detected(
            name in "[a-z]{1,40}",
            size in 0_u64..1 << 30,
            mode in 0_u32..0o7777,
            mtime in any::<u32>(),
        ) {
            let bytes = header(|h| {
                h.set_path(&name).unwrap();
                h.set_size(size);
                h.set_mode(mode);
                h.set_mtime(u64::from(mtime));
            });
            prop_assert!(looks_like_tar(&bytes, 10_240));
        }
    }
}
