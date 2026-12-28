//! QCOW2 images (QEMU), versions 2 and 3, read-only: the active state of the
//! disk through its two-level cluster table. All fields are big-endian.
//!
//! The header (cluster 0) gives the cluster size (512 B – 2 MiB), the virtual
//! size and the L1 table. Each L1 entry points to an L2 table of one cluster;
//! each L2 entry describes one cluster of the disk: unallocated or a zero
//! cluster (reads as zeros), a cluster of the image, or a compressed cluster
//! (deflate, or zstd when the version 3 compression type says so). Extended L2
//! entries (subclusters) add a bitmap of 32 allocated / zero subclusters.
//!
//! Opening reads the header and the L1 table as far as the virtual size needs
//! it (checked: bounded by the size, inside the image, outside the header);
//! L2 tables are read on demand when the disk is read and kept in a small
//! cache ([`L2_CACHE_BYTES`]). Refcount tables and bitmaps are not needed
//! for reading and are never read; of the header extensions, only the ones
//! below.
//!
//! Internal snapshots (`qemu-img snapshot -c`): the snapshot table
//! (`snapshots_offset`, `nb_snapshots`) is read when the snapshots are listed
//! ([`Disk::snapshots`], not when the image is opened) and each snapshot's L1
//! table when it is opened ([`Disk::snapshot`]): a read-only disk of the
//! snapshot's size mapped like the current state, sharing its backing file
//! (unallocated clusters read through it), external data file and
//! encryption. Bounds: at most [`MAX_SNAPSHOTS`] entries and 64 MiB of table
//! (QEMU's limit), extra data of at most 1 KiB per entry, IDs and names read
//! up to [`SNAPSHOT_NAME_BYTES`]; a snapshot's L1 table is checked like the
//! current one and must lie outside it and the snapshot table. A damaged
//! table or L1 table refuses only the snapshots ([`SNAPSHOT_TABLE_MESSAGE`],
//! [`SNAPSHOT_L1_MESSAGE`]): the current state opens all the same. Writing
//! the current state never changes what a snapshot holds (see
//! `qcow2_write.rs`: clusters shared with snapshots are copied first).
//!
//! Backing files (overlays, `qemu-img create -b`): the header names the
//! backing file (`backing_file_offset`, at most [`MAX_BACKING_NAME`] bytes of
//! UTF-8 without NUL, in the header cluster) and the backing format header
//! extension (`0xE2792ACA`) its format, which becomes the format hint of the
//! disk's [`ParentLink`] (any container format: `raw`, `qcow2`, `vpc`,
//! `vhdx`, `vdi`, `vmdk`; without it, or for other formats, the probe
//! decides). `parent.rs` finds the file relative to the image's folder, as
//! QEMU does; QCOW2 stores no identity of its backing file, so only files
//! named like disk images are taken (`parent::NAME_RULE`). Unallocated
//! clusters and unallocated subclusters read through the backing file
//! ([`Backing::Parent`]; zeros past its end, as the specification says);
//! zero clusters and subclusters read as zeros.
//!
//! External data files (incompatible bit 2, the name in header extension
//! `0x44415441`): data clusters lie in that file at their guest offset (the
//! L2 entry's offset must be it; offset 0 is allocated when the COPIED flag
//! is set), not counted by refcounts, and read as zeros past its end; the
//! metadata stays in the image. The file is opened like the extents of a VMDK
//! image ([`open_data_file`]): next to a local image only, by its stored
//! relative path (without `..`) or its plain name in the image's folder,
//! checked like a parent image (a regular file after following links, no
//! FIFO or device, opened without blocking). Images with an external data
//! file are read-only ([`DATA_FILE_WRITE_MESSAGE`]): the image names the
//! file, and nothing confirms that the file belongs to it (a hostile image
//! could name any other file of the folder, such as another image).
//!
//! Refused with a reason: unknown incompatible features, the corrupt bit, a
//! damaged backing file name, an external data file that is missing or not
//! named, and compressed clusters in an image with an external data file
//! (the specification forbids them). The dirty bit only says that the
//! refcounts may be stale, which does not matter for reading: such images
//! open.
//!
//! Encrypted images open once unlocked (the container-level unlock hook,
//! [`Disk::locked`]): LUKS (`encrypt.format=luks`, crypt method 2: a
//! LUKS1 header in clusters of the image that the full disk encryption
//! header extension points to; the data encrypted with IV numbers counted
//! from the start of the image file, as QEMU does) and the legacy AES
//! (`encrypt.format=aes`, crypt method 1: AES-128-CBC with `plain64` IVs of
//! the logical 512-byte sector, the key being the first 16 bytes of the
//! password padded with zeros; no key check, so a wrong password is told by
//! the decrypted disk: [`crypt::looks_decrypted`]). Refused with a reason:
//! other crypt methods, a missing or damaged encryption header, LUKS headers
//! [`crypt::luks`] refuses, and compressed clusters in an encrypted image
//! (QEMU never writes them).
//!
//! Writing is in `qcow2_write.rs` (and the refcount rebuild of images with
//! the dirty bit in `qcow2_rebuild.rs`), LUKS-encrypted images included (new
//! clusters encrypted with the image's key); images it cannot change (a
//! missing or damaged refcount table, an external data file, a dirty image
//! too large to rebuild, the legacy AES encryption, which QEMU only reads
//! any more) open read-only with the reason ([`write_support`]).
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::i18n::{Fill, gettext};
use crate::n_;

use std::path::{Path, PathBuf};

use super::container::{Container, ContainerInput, ContainerKind, ContainerProbe, Siblings};
use super::crypt::{
    self, CipherSpec, Decryption, EncryptedVolume, IvNumbers, LockedImage, LockedVolume,
    UnlockError,
};
use super::device::{
    Backing, BlockMap, Chunk, Codec, Disk, Extent, FileAccess, ImageFiles, MAX_STORED_CHUNK_BYTES,
    ParentLink, WriteSupport,
};
use super::diagnosis::{Category, Fact, Item, Refusal};
use super::filesystem::VolumeReader;
use super::parent::{self, PinnedFile};
use super::snapshot::{InternalSnapshot, InternalSnapshots};
use super::{DiskError, be32, be64, invalid, read_at};
use crate::archive::fat::Region;
use crate::vfs::{CancelToken, ReadSeek};

/// The QCOW2 container, for [`super::CONTAINERS`].
pub const QCOW2: ContainerKind = ContainerKind::new(&Qcow2Container);

const MAGIC: &[u8; 4] = b"QFI\xfb";
/// The version 2 header (and the start of the version 3 one).
const V2_HEADER: usize = 72;
/// The fixed part of the version 3 header.
const V3_HEADER: usize = 104;
/// [`V3_HEADER`] as the header field holds it.
const V3_HEADER_LEN: u32 = 104;
const MIN_CLUSTER_BITS: u32 = 9;
const MAX_CLUSTER_BITS: u32 = 21;
/// Extended L2 entries need subclusters of at least 512 bytes (QEMU: clusters
/// of 16 KiB and more).
const MIN_EXTENDED_CLUSTER_BITS: u32 = 14;
/// Most L1 entries read (QEMU's limit: a 32 MiB table).
pub(super) const MAX_L1_ENTRIES: u64 = 4 << 20;
/// Bytes of L2 tables a disk keeps (at least one table).
pub(super) const L2_CACHE_BYTES: usize = 4 << 20;
/// Longest backing file name (QEMU's limit).
const MAX_BACKING_NAME: u32 = 1023;
/// Chunks in which the L1 table is read.
pub(super) const L1_CHUNK: usize = 64 * 1024;
/// Most internal snapshots listed (QEMU allows 65536; images with more are
/// refused with the reason: their folder cannot be listed).
pub(super) const MAX_SNAPSHOTS: u32 = 4096;
/// Largest snapshot table (QEMU's limit).
const MAX_SNAPSHOT_TABLE_BYTES: u64 = 64 << 20;
/// Most extra data of a snapshot table entry (QEMU's limit).
const MAX_SNAPSHOT_EXTRA: u64 = 1024;
/// Bytes of a snapshot's ID and name read (longer ones are cut).
const SNAPSHOT_NAME_BYTES: u64 = 512;
/// The fixed part of a snapshot table entry.
const SNAPSHOT_ENTRY: usize = 40;

/// Bits 9–55 of L1 and standard L2 entries: a host offset.
pub(super) const OFFSET_MASK: u64 = 0x00FF_FFFF_FFFF_FE00;
/// The cluster's refcount is exactly one (irrelevant for reading; writing
/// changes such clusters in place only).
pub(super) const COPIED: u64 = 1 << 63;
pub(super) const COMPRESSED: u64 = 1 << 62;
/// Version 3 standard L2 entries: the cluster reads as zeros.
pub(super) const ZERO: u64 = 1;
pub(super) const L1_RESERVED: u64 = !(OFFSET_MASK | COPIED);
pub(super) const L2_RESERVED: u64 = !(OFFSET_MASK | COPIED | COMPRESSED | ZERO);

/// Header fields (byte offsets) that writing uses: the refcount table offset
/// (8 bytes) followed by its length in clusters (4 bytes), and the autoclear
/// feature bits (8 bytes).
pub(super) const REFCOUNT_TABLE_AT: u64 = 48;
pub(super) const INCOMPATIBLE_AT: u64 = 72;
pub(super) const AUTOCLEAR_AT: u64 = 88;
/// Largest refcount table accepted for writing (QEMU's limit: 8 MiB).
pub(super) const MAX_REFCOUNT_TABLE_BYTES: u64 = 8 << 20;

/// Incompatible feature bits (version 3).
pub(super) const DIRTY: u64 = 1;
const CORRUPT: u64 = 1 << 1;
const EXTERNAL_DATA: u64 = 1 << 2;
const COMPRESSION_TYPE: u64 = 1 << 3;
const EXTENDED_L2: u64 = 1 << 4;
const KNOWN_INCOMPATIBLE: u64 = DIRTY | CORRUPT | EXTERNAL_DATA | COMPRESSION_TYPE | EXTENDED_L2;

/// Refused for images with a backing file whose name cannot be read.
pub const BACKING_MESSAGE: &str =
    // Translators: the backing file of a QCOW2 image is its parent image.
    n_!("the backing file name of this QCOW2 image is damaged");
/// The `crypt_method` of legacy AES encryption.
const CRYPT_AES: u32 = 1;
/// The `crypt_method` of LUKS encryption.
const CRYPT_LUKS: u32 = 2;
/// The header extension that ends the list.
const EXTENSION_END: u32 = 0;
/// The full disk encryption header extension: where the LUKS header lies.
const EXTENSION_CRYPTO: u32 = 0x0537_BE77;
/// The backing file format name header extension (a string, no NUL).
const EXTENSION_BACKING_FORMAT: u32 = 0xE279_2ACA;
/// The external data file name header extension (a string, no NUL).
const EXTENSION_DATA_FILE: u32 = 0x4441_5441;
/// Longest backing format name looked at (QEMU's are a few letters).
const MAX_FORMAT_NAME: u64 = 64;
/// Longest external data file name accepted.
const MAX_DATA_FILE_NAME: u64 = 4096;
/// Most header extensions looked at.
const MAX_EXTENSIONS: usize = 256;
/// Most bytes of L2 tables read to look for compressed clusters in an
/// encrypted image when it is opened (the reader refuses any it meets later).
const MAX_COMPRESSED_SCAN: u64 = 64 << 20;

/// Refused for encryption methods other than AES and LUKS.
pub const CRYPT_METHOD_MESSAGE: &str =
    // Translators: QCOW2 is the disk image format of QEMU.
    n_!("the encryption method of this QCOW2 image is not supported");
/// Refused for LUKS-encrypted images whose LUKS header cannot be found.
pub const CRYPTO_HEADER_MESSAGE: &str =
    n_!("the encryption header of this QCOW2 image is missing or damaged");
/// Refused for encrypted images with compressed clusters.
pub const COMPRESSED_ENCRYPTED_MESSAGE: &str =
    n_!("encrypted QCOW2 images with compressed clusters are not supported");
/// Refused for images whose data lies in an external file that is not next
/// to a local image (inside an archive).
pub const EXTERNAL_DATA_MESSAGE: &str =
    n_!("the external data file of this QCOW2 image is read only next to a local image");
/// Refused for images with the external data file bit but no usable name.
pub const DATA_FILE_NAME_MESSAGE: &str =
    n_!("the QCOW2 image does not name its external data file");
/// Refused for images with an external data file and compressed clusters.
pub const COMPRESSED_DATA_FILE_MESSAGE: &str =
    n_!("a QCOW2 image with an external data file has a compressed cluster");
/// Why an image with an external data file is read-only.
pub const DATA_FILE_WRITE_MESSAGE: &str =
    // Translators: the external data file holds the data of a QCOW2 image.
    n_!(
        "QCOW2 images with an external data file are read-only: the data file could belong to another image"
    );
/// Refused for images whose snapshot table cannot be read.
pub const SNAPSHOT_TABLE_MESSAGE: &str =
    // Translators: internal snapshots are earlier states of a disk image
    // kept inside it; the snapshot table lists them.
    n_!("the snapshot table of this QCOW2 image is damaged");
/// Refused for images with more snapshots than are listed.
pub const SNAPSHOT_COUNT_MESSAGE: &str = n_!("the QCOW2 image has too many snapshots to list");
/// Refused for a snapshot whose L1 table cannot be read.
pub const SNAPSHOT_L1_MESSAGE: &str =
    // Translators: the L1 table is the QCOW2 table that maps a snapshot's
    // disk.
    n_!("the L1 table of this QCOW2 snapshot is damaged");
/// Refused for images marked corrupt.
pub const CORRUPT_MESSAGE: &str =
    n_!("the QCOW2 image is marked as corrupt; “qemu-img check -r all” can repair it");
/// Refused for images with incompatible features this reader does not know.
pub const FEATURES_MESSAGE: &str = n_!("the QCOW2 image uses features that are not supported");
/// Why an image with the dirty bit whose refcounts are too many to rebuild
/// is read-only ([`super::qcow2_rebuild::MAX_REBUILD_CLUSTERS`]).
pub const DIRTY_WRITE_MESSAGE: &str =
    // Translators: refcounts count the users of each cluster of a QCOW2
    // image; “qemu-img check -r all” is a command; keep it as it is.
    n_!(
        "The QCOW2 image was not closed cleanly and is too large to rebuild its refcounts; “qemu-img check -r all” can repair it"
    );
/// Why an image with the legacy AES encryption is read-only.
pub const AES_WRITE_MESSAGE: &str =
    // Translators: AES is a cipher, QCOW2 the disk image format and QEMU
    // the program that makes such images.
    n_!("Legacy AES-encrypted QCOW2 images are read-only (QEMU no longer writes them)");
/// Why an image without a usable refcount table is read-only.
pub const REFCOUNT_WRITE_MESSAGE: &str =
    // Translators: the refcount table is the QCOW2 table that counts the
    // users of each cluster; “qemu-img check -r all” is a command.
    n_!(
        "The refcount table of the QCOW2 image is missing or damaged; “qemu-img check -r all” can repair it"
    );

/// A refusal of the image with the items that block it (raw header values).
fn refusal(
    category: Category,
    message: &'static str,
    items: Vec<Item>,
    version: u32,
    incompatible: u64,
) -> DiskError {
    Refusal {
        category,
        message: gettext(message),
        items,
        facts: vec![
            Fact::new(n_!("Version"), version.to_string()),
            Fact::new(n_!("Incompatible features"), format!("0x{incompatible:X}")),
        ],
    }
    .into()
}

/// The feature bits above the known ones, as items: `incompatible bit 5`.
fn unknown_feature_items(unknown: u64) -> Vec<Item> {
    (0..64)
        .filter(|bit| unknown & (1_u64 << bit) != 0)
        .map(|bit| {
            Item::new(
                format!("incompatible_features bit {bit}"),
                format!("0x{:X}", 1_u64 << bit),
            )
        })
        .collect()
}

fn damaged(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

/// Whether `head` (the first bytes of an image) starts with the QCOW magic
/// (any version: unsupported versions are refused with a reason).
pub(super) fn is_header(head: &[u8]) -> bool {
    head.starts_with(MAGIC)
}

/// The version, cluster size, compression and flags of the QCOW2 image, for
/// previews.
pub(super) fn info<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
) -> super::describe::ContainerInfo {
    let mut info = super::describe::ContainerInfo::default();
    let mut header = [0; V3_HEADER + 8];
    if len < V2_HEADER as u64 || read_at(reader, len, 0, &mut header[..V2_HEADER]).is_err() {
        return info;
    }
    if !is_header(&header) {
        return info;
    }
    let version = be32(&header, 4);
    info.version = Some(version.to_string());
    let cluster_bits = be32(&header, 20);
    if (MIN_CLUSTER_BITS..=MAX_CLUSTER_BITS).contains(&cluster_bits) {
        info.block_bytes = Some(1 << cluster_bits);
    }
    info.notes.extend(match be32(&header, 32) {
        0 => None,
        CRYPT_AES => Some(n_!("Encrypted (AES, legacy)")),
        CRYPT_LUKS => Some(n_!("Encrypted (LUKS)")),
        _ => Some(n_!("Encrypted")),
    });
    if be64(&header, 8) != 0 {
        info.notes.push(n_!("Differencing (has a backing file)"));
    }
    if be32(&header, 60) != 0 {
        info.notes.push(n_!("Internal snapshots"));
    }
    info.compression = Some(n_!("Deflate"));
    if version == 3 && read_at(reader, len, 0, &mut header).is_ok() {
        let incompatible = be64(&header, 72);
        if incompatible & DIRTY != 0 {
            info.notes.push(n_!("Not cleanly closed"));
        }
        if incompatible & CORRUPT != 0 {
            info.notes.push(n_!("Marked as corrupt"));
        }
        if incompatible & EXTERNAL_DATA != 0 {
            info.notes.push(n_!("External data file"));
        }
        if incompatible & EXTENDED_L2 != 0 {
            info.notes.push(n_!("Subclusters"));
        }
        if incompatible & COMPRESSION_TYPE != 0
            && be32(&header, 100) >= V3_HEADER_LEN
            && header.get(104) == Some(&1)
        {
            info.compression = Some(n_!("Zstandard"));
        }
    }
    info
}

/// The checked header fields the map needs (and those writing needs, not
/// checked here: [`write_support`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct Layout {
    /// Version 3: standard L2 entries may have the zero flag.
    pub(super) zero_flag: bool,
    pub(super) cluster_bits: u32,
    pub(super) extended: bool,
    pub(super) codec: Codec,
    pub(super) disk_size: u64,
    pub(super) l1_at: u64,
    pub(super) l1_entries: u64,
    /// The header's `l1_size`: the entries the L1 table has (at least
    /// `l1_entries`; not checked here: the refcount rebuild reads them all).
    pub(super) l1_size: u32,
    pub(super) refcount_table_at: u64,
    pub(super) refcount_table_clusters: u32,
    /// Refcounts are `1 << refcount_order` bits wide (4 in version 2).
    pub(super) refcount_order: u32,
    pub(super) dirty: bool,
    /// The incompatible feature bits as stored (version 3; 0 for version 2).
    pub(super) incompatible: u64,
    /// Version 3 autoclear feature bits (cleared before the first change).
    pub(super) autoclear: u64,
    /// 0, [`CRYPT_AES`] or [`CRYPT_LUKS`].
    pub(super) crypt_method: u32,
    /// Where the backing file name is and its length (checked: inside the
    /// header cluster, at most [`MAX_BACKING_NAME`] bytes); `None`: no
    /// backing file. Unallocated clusters read through it.
    pub(super) backing: Option<(u64, u32)>,
    /// Data clusters lie in the external data file (file 1 of the disk), at
    /// their guest offset.
    pub(super) data_file: bool,
    /// Where the LUKS header of a [`CRYPT_LUKS`] image lies (checked: whole
    /// clusters inside the image, after the header, outside the L1 table).
    pub(super) crypto_header: Option<Region>,
    pub(super) version: u32,
    /// The number of internal snapshots and where their table is (not
    /// checked here: [`snapshot_table`]).
    pub(super) snapshot_count: u32,
    pub(super) snapshots_at: u64,
}

impl Layout {
    pub(super) fn cluster(&self) -> u64 {
        1 << self.cluster_bits
    }

    /// Bytes of an L2 entry: 16 with extended L2 entries (the entry and its
    /// subcluster bitmap), 8 otherwise.
    pub(super) fn entry_bytes(&self) -> u64 {
        if self.extended { 16 } else { 8 }
    }

    /// The L1 table's range in the image.
    pub(super) fn l1_range(&self) -> (u64, u64) {
        (self.l1_at, self.l1_at + self.l1_entries * 8)
    }

    /// What unallocated clusters and subclusters read: the backing file's
    /// bytes, or zeros without one.
    pub(super) fn absent(&self) -> Backing {
        if self.backing.is_some() {
            Backing::Parent
        } else {
            Backing::Zero
        }
    }
}

pub(super) fn layout<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
) -> Result<Layout, DiskError> {
    let mut header = [0; V3_HEADER + 8];
    if len < V2_HEADER as u64 {
        return Err(invalid(crate::n_!("not a QCOW2 image")));
    }
    read_at(reader, len, 0, &mut header[..V2_HEADER])?;
    if !is_header(&header) {
        return Err(invalid(crate::n_!("not a QCOW2 image")));
    }
    let version = be32(&header, 4);
    if version != 2 && version != 3 {
        return Err(Refusal::features(
            gettext("only QCOW2 images of versions 2 and 3 are supported"),
            vec![Item::new("version", version.to_string())],
        )
        .into());
    }
    let backing_at = be64(&header, 8);
    let backing_size = be32(&header, 16);
    let cluster_bits = be32(&header, 20);
    let disk_size = be64(&header, 24);
    let crypt_method = be32(&header, 32);
    let l1_size = be32(&header, 36);
    let l1_at = be64(&header, 40);
    let refcount_table_at = be64(&header, 48);
    let refcount_table_clusters = be32(&header, 56);
    if crypt_method > CRYPT_LUKS {
        return Err(refusal(
            Category::Encrypted,
            CRYPT_METHOD_MESSAGE,
            vec![Item::new("crypt_method", crypt_method.to_string())],
            version,
            0,
        ));
    }
    if !(MIN_CLUSTER_BITS..=MAX_CLUSTER_BITS).contains(&cluster_bits) {
        return Err(invalid(crate::n_!("unsupported QCOW2 cluster size")));
    }
    let cluster = 1_u64 << cluster_bits;
    let backing = if backing_at == 0 {
        None
    } else {
        // QEMU's limits: the name lies in the header cluster.
        let inside = backing_at
            .checked_add(u64::from(backing_size))
            .is_some_and(|end| end <= cluster.min(len));
        if backing_size == 0 || backing_size > MAX_BACKING_NAME || !inside {
            return Err(refusal(
                Category::Damaged,
                BACKING_MESSAGE,
                vec![
                    Item::new("backing_file_offset", format!("0x{backing_at:X}")),
                    Item::new("backing_file_size", backing_size.to_string()),
                ],
                version,
                0,
            ));
        }
        Some((backing_at, backing_size))
    };
    let mut header_len = V2_HEADER as u64;
    let (incompatible, compression_type, autoclear, refcount_order) = if version == 3 {
        read_at(reader, len, 0, &mut header[..V3_HEADER])?;
        let raw_len = be32(&header, 100);
        if raw_len < V3_HEADER_LEN || u64::from(raw_len) > cluster {
            return Err(invalid(crate::n_!("the QCOW2 header is damaged")));
        }
        header_len = u64::from(raw_len);
        let compression_type = if raw_len > V3_HEADER_LEN {
            read_at(
                reader,
                len,
                V3_HEADER as u64,
                &mut header[V3_HEADER..=V3_HEADER],
            )?;
            header[V3_HEADER]
        } else {
            0
        };
        (
            be64(&header, 72),
            compression_type,
            be64(&header, 88),
            be32(&header, 96),
        )
    } else {
        (0, 0, 0, 4)
    };
    if incompatible & !KNOWN_INCOMPATIBLE != 0 {
        return Err(refusal(
            Category::Features,
            FEATURES_MESSAGE,
            unknown_feature_items(incompatible & !KNOWN_INCOMPATIBLE),
            version,
            incompatible,
        ));
    }
    if incompatible & CORRUPT != 0 {
        return Err(refusal(
            Category::Damaged,
            CORRUPT_MESSAGE,
            vec![Item::new("corrupt (incompatible_features bit 1)", "0x2")],
            version,
            incompatible,
        ));
    }
    let codec = match compression_type {
        0 => Codec::Deflate,
        1 if incompatible & COMPRESSION_TYPE != 0 => Codec::Zstd,
        _ => return Err(invalid(crate::n_!("unsupported QCOW2 compression type"))),
    };
    let extended = incompatible & EXTENDED_L2 != 0;
    if extended && cluster_bits < MIN_EXTENDED_CLUSTER_BITS {
        return Err(invalid(crate::n_!("unsupported QCOW2 cluster size")));
    }
    // Where the LUKS header is, before anything else of an encrypted image
    // is checked.
    let crypto_header = if crypt_method == CRYPT_LUKS {
        Some(
            crypto_header(reader, len, header_len, cluster).map_err(|items| {
                refusal(
                    Category::Encrypted,
                    CRYPTO_HEADER_MESSAGE,
                    items,
                    version,
                    incompatible,
                )
            })?,
        )
    } else {
        None
    };
    // The bytes one L1 entry covers: an L2 table of 8- or 16-byte entries.
    let cover_bits = 2 * cluster_bits - if extended { 4 } else { 3 };
    let l1_entries = disk_size.div_ceil(1 << cover_bits);
    if l1_entries > u64::from(l1_size) {
        return Err(invalid(crate::n_!(
            "the QCOW2 L1 table is smaller than the disk"
        )));
    }
    if l1_entries > MAX_L1_ENTRIES {
        return Err(invalid(crate::n_!("the QCOW2 L1 table is too large")));
    }
    if l1_entries > 0 {
        l1_at
            .checked_add(l1_entries * 8)
            .filter(|end| *end <= len)
            .ok_or(invalid(crate::n_!(
                "the QCOW2 L1 table lies outside the image"
            )))?;
        if !l1_at.is_multiple_of(cluster) {
            return Err(invalid(crate::n_!(
                "the QCOW2 L1 table is not aligned to a cluster"
            )));
        }
        if l1_at < cluster {
            return Err(invalid(crate::n_!(
                "the QCOW2 L1 table overlaps the header"
            )));
        }
    }
    if let Some(header) = crypto_header {
        let l1 = (l1_at, l1_at + l1_entries * 8);
        if overlaps((header.offset, header.offset + header.len), l1) {
            return Err(refusal(
                Category::Encrypted,
                CRYPTO_HEADER_MESSAGE,
                vec![Item::new(
                    "full disk encryption header",
                    "overlaps the L1 table",
                )],
                version,
                incompatible,
            ));
        }
    }
    Ok(Layout {
        zero_flag: version == 3,
        cluster_bits,
        extended,
        codec,
        disk_size,
        l1_at,
        l1_entries,
        l1_size,
        refcount_table_at,
        refcount_table_clusters,
        refcount_order,
        dirty: incompatible & DIRTY != 0,
        incompatible,
        autoclear,
        crypt_method,
        backing,
        data_file: incompatible & EXTERNAL_DATA != 0,
        crypto_header,
        version,
        snapshot_count: be32(&header, 60),
        snapshots_at: be64(&header, 64),
    })
}

/// The header extensions of an image of `len` bytes: their kinds, and where
/// their data is and how long. They start at `start` (the header length) and
/// end with the cluster; each is a type, a length and data padded to 8 bytes,
/// the list ends with type 0 (at most [`MAX_EXTENSIONS`] are looked at). The
/// items say what is damaged.
fn extensions<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    start: u64,
    cluster: u64,
) -> Result<Vec<(u32, u64, u64)>, Vec<Item>> {
    let end = cluster.min(len);
    let damaged = || {
        vec![Item::new(
            "header extensions",
            crate::n_!("the header extensions are damaged"),
        )]
    };
    let mut found = Vec::new();
    let mut at = start;
    for _ in 0..MAX_EXTENSIONS {
        let mut head = [0; 8];
        if at.checked_add(8).is_none_or(|next| next > end)
            || read_at(reader, len, at, &mut head).is_err()
        {
            return Err(damaged());
        }
        let kind = be32(&head, 0);
        let size = u64::from(be32(&head, 4));
        let data = at + 8;
        if kind == EXTENSION_END {
            break;
        }
        if data.checked_add(size).is_none_or(|data_end| data_end > end) {
            return Err(damaged());
        }
        found.push((kind, data, size));
        // Data is padded to a multiple of 8 bytes.
        at = data + size.div_ceil(8) * 8;
    }
    Ok(found)
}

/// The string header extension `kind` of `found` (from [`extensions`]): at
/// most `max` bytes of UTF-8 without NUL, or `None` (missing, or not such a
/// string).
fn extension_string<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    found: &[(u32, u64, u64)],
    kind: u32,
    max: u64,
) -> Option<String> {
    let (_, at, size) = found.iter().find(|(found, ..)| *found == kind)?;
    if *size == 0 || *size > max {
        return None;
    }
    // At most `max` bytes (checked above).
    let mut bytes = vec![0; usize::try_from(*size).ok()?];
    read_at(reader, len, *at, &mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Where the full disk encryption header extension says the LUKS header
/// lies: whole clusters inside the image of `len` bytes, after the header
/// cluster (the header extensions start at `start`, see [`extensions`]).
/// Refused with the items that are wrong.
fn crypto_header<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    start: u64,
    cluster: u64,
) -> Result<Region, Vec<Item>> {
    let found = extensions(reader, len, start, cluster).map_err(|_| {
        vec![Item::new(
            "full disk encryption header",
            crate::n_!("the header extensions are damaged"),
        )]
    })?;
    let Some((_, data, size)) = found.iter().find(|(kind, ..)| *kind == EXTENSION_CRYPTO) else {
        return Err(vec![Item::named(
            "full disk encryption header extension (0x0537BE77) missing",
        )]);
    };
    if *size != 16 {
        return Err(vec![Item::new(
            "full disk encryption header extension length",
            size.to_string(),
        )]);
    }
    let mut fields = [0; 16];
    read_at(reader, len, *data, &mut fields).map_err(|_| {
        vec![Item::new(
            "full disk encryption header",
            crate::n_!("the header extensions are damaged"),
        )]
    })?;
    let offset = be64(&fields, 0);
    let length = be64(&fields, 8);
    let inside = offset
        .checked_add(length)
        .is_some_and(|header_end| header_end <= len);
    if offset < cluster || !offset.is_multiple_of(cluster) || length == 0 || !inside {
        return Err(vec![
            Item::new(
                "full disk encryption header offset",
                format!("0x{offset:X}"),
            ),
            Item::new("full disk encryption header length", length.to_string()),
        ]);
    }
    Ok(Region {
        offset,
        len: length,
    })
}

/// The header length of the image (where its header extensions start): 72
/// bytes for version 2, the header's own field for version 3 (checked by
/// [`layout`]).
fn header_len<R: Read + Seek + ?Sized>(reader: &mut R, len: u64, layout: &Layout) -> u64 {
    if layout.version == 2 {
        return V2_HEADER as u64;
    }
    let mut field = [0; 4];
    match read_at(reader, len, 100, &mut field) {
        Ok(()) => u64::from(u32::from_be_bytes(field)),
        Err(_) => V3_HEADER as u64,
    }
}

/// The container a QCOW2 backing format name stands for (QEMU's driver
/// names); `None` for others (the probe decides).
fn format_hint(name: &str) -> Option<ContainerKind> {
    match name {
        "raw" => Some(ContainerKind::RAW),
        "qcow2" => Some(QCOW2),
        "vpc" => Some(ContainerKind::VHD),
        "vhdx" => Some(ContainerKind::VHDX),
        "vdi" => Some(ContainerKind::VDI),
        "vmdk" => Some(ContainerKind::VMDK),
        _ => None,
    }
}

/// The parent link of an image with a backing file (`layout.backing`): its
/// name, and the format hint of the backing format header extension.
fn backing_link<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    layout: &Layout,
) -> Result<Option<ParentLink>, DiskError> {
    let Some((at, size)) = layout.backing else {
        return Ok(None);
    };
    let name_refusal = || {
        refusal(
            Category::Damaged,
            BACKING_MESSAGE,
            vec![
                Item::new("backing_file_offset", format!("0x{at:X}")),
                Item::new("backing_file_size", size.to_string()),
            ],
            layout.version,
            0,
        )
    };
    // At most MAX_BACKING_NAME bytes (checked by `layout`).
    let mut name = vec![0; usize::try_from(size).unwrap_or(0)];
    read_at(reader, len, at, &mut name).map_err(|_| name_refusal())?;
    if name.contains(&0) {
        return Err(name_refusal());
    }
    let name = String::from_utf8(name).map_err(|_| name_refusal())?;
    // A damaged extension list only loses the hint: the probe decides.
    let start = header_len(reader, len, layout);
    let format = extensions(reader, len, start, layout.cluster())
        .ok()
        .and_then(|found| {
            extension_string(
                reader,
                len,
                &found,
                EXTENSION_BACKING_FORMAT,
                MAX_FORMAT_NAME,
            )
        })
        .and_then(|format| format_hint(&format));
    Ok(Some(ParentLink {
        paths: vec![name],
        identities: Vec::new(),
        format,
    }))
}

/// The external data file of a QCOW2 image: file 1 of its disk, opened once
/// and checked like a parent image (`parent::inspect`).
#[derive(Debug)]
struct DataFile {
    file: PinnedFile,
}

impl ImageFiles for DataFile {
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>> {
        if file != 1 {
            return Err(damaged(crate::n_!(
                "the disk image refers to a file it does not have"
            )));
        }
        Ok(Box::new(self.file.reader()))
    }
}

/// The candidate paths of the external data file `stored` of an image in
/// `dir`: the stored relative path (no absolute, network or drive paths, no
/// `..`), then its file name in `dir`.
fn data_file_candidates(stored: &str, dir: &Path) -> Vec<PathBuf> {
    let parts: Vec<&str> = stored
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let mut candidates = Vec::new();
    let relative = !stored.starts_with(['/', '\\'])
        && !parts.is_empty()
        && parts
            .iter()
            .all(|part| *part != ".." && !part.contains(':'));
    if relative {
        let mut path = dir.to_path_buf();
        path.extend(&parts);
        candidates.push(path);
    }
    if let Some(name) = parts.last().filter(|name| Siblings::is_plain_name(name)) {
        let path = dir.join(name);
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    candidates
}

/// Opens the external data file the image `reader` of `len` bytes names
/// (with `layout`), next to the local image of `siblings`: the file and its
/// length.
fn open_data_file<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    layout: &Layout,
    siblings: Option<&Siblings>,
) -> Result<(DataFile, u64), DiskError> {
    let start = header_len(reader, len, layout);
    let stored = extensions(reader, len, start, layout.cluster())
        .ok()
        .and_then(|found| {
            extension_string(reader, len, &found, EXTENSION_DATA_FILE, MAX_DATA_FILE_NAME)
        });
    let feature = Item::new("external data file (incompatible_features bit 2)", "0x4");
    let Some(stored) = stored else {
        return Err(refusal(
            Category::Damaged,
            DATA_FILE_NAME_MESSAGE,
            vec![
                feature,
                Item::named("external data file name extension (0x44415441) missing or damaged"),
            ],
            layout.version,
            EXTERNAL_DATA,
        ));
    };
    let shown: String = stored
        .chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect();
    let Some(siblings) = siblings else {
        return Err(refusal(
            Category::Features,
            EXTERNAL_DATA_MESSAGE,
            vec![feature, Item::new("external data file", shown)],
            layout.version,
            EXTERNAL_DATA,
        ));
    };
    let mut items = vec![feature, Item::new("external data file", shown.clone())];
    for path in data_file_candidates(&stored, siblings.dir()) {
        match parent::inspect(&path) {
            Ok((file, file_len, _)) => {
                let file = PinnedFile::new(file);
                return Ok((DataFile { file }, file_len));
            }
            Err(why) => items.push(Item::new("tried", format!("{}: {why}", path.display()))),
        }
    }
    Err(Refusal {
        category: Category::Features,
        // Translators: {name} is the file name of the external data file
        // that holds the data of a QCOW2 disk image.
        message: gettext("The external data file {name} of this QCOW2 image was not found")
            .fill(&[("name", &shown)]),
        items,
        facts: vec![Fact::new(n_!("Version"), layout.version.to_string())],
    }
    .into())
}

/// Whether the disk of an image with `layout` (`len` bytes) can be changed:
/// not with an external data file ([`DATA_FILE_WRITE_MESSAGE`]), or a
/// refcount table that is missing, too large, outside the image or
/// overlapping the header or the L1 table (its entries are checked when a
/// writer opens it). Images with the dirty bit (stale refcounts) get new
/// refcounts before the first change (`qcow2_rebuild.rs`), so their own
/// refcount table does not matter; they are read-only only when their file
/// has more clusters than a rebuild counts ([`DIRTY_WRITE_MESSAGE`]).
/// Internal snapshots and extended L2 entries are written (see
/// `qcow2_write.rs`), and so are LUKS-encrypted images once unlocked; images
/// with the legacy AES encryption are read-only ([`AES_WRITE_MESSAGE`]).
pub(super) fn write_support(layout: &Layout, len: u64) -> WriteSupport {
    if layout.data_file {
        return WriteSupport::ReadOnly(DATA_FILE_WRITE_MESSAGE);
    }
    if layout.crypt_method == CRYPT_AES {
        return WriteSupport::ReadOnly(AES_WRITE_MESSAGE);
    }
    let cluster = layout.cluster();
    if layout.dirty {
        if len.div_ceil(cluster) > super::qcow2_rebuild::MAX_REBUILD_CLUSTERS {
            return WriteSupport::ReadOnly(DIRTY_WRITE_MESSAGE);
        }
        if layout.refcount_order > 6 {
            return WriteSupport::ReadOnly(REFCOUNT_WRITE_MESSAGE);
        }
        return WriteSupport::Writable(super::qcow2_write::open);
    }
    let table_bytes = u64::from(layout.refcount_table_clusters) * cluster;
    let table = (
        layout.refcount_table_at,
        layout.refcount_table_at.saturating_add(table_bytes),
    );
    let usable = layout.refcount_order <= 6
        && table_bytes > 0
        && table_bytes <= MAX_REFCOUNT_TABLE_BYTES
        && table.0 >= cluster
        && table.0.is_multiple_of(cluster)
        && table.1 <= len
        && !overlaps(table, layout.l1_range());
    if !usable {
        return WriteSupport::ReadOnly(REFCOUNT_WRITE_MESSAGE);
    }
    WriteSupport::Writable(super::qcow2_write::open)
}

/// The L1 table as stored (with the COPIED flag; [`OFFSET_MASK`] gives the
/// image offset of each L2 table, 0: none, the range reads as zeros), each
/// entry checked to point to a cluster inside the image after the header and
/// outside the L1 table.
pub(super) fn read_l1<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    layout: &Layout,
) -> Result<Vec<u64>, DiskError> {
    let cluster = 1_u64 << layout.cluster_bits;
    let l1_end = layout.l1_at + layout.l1_entries * 8;
    // At most MAX_L1_ENTRIES, and the table lies inside the image (checked).
    let entries = usize::try_from(layout.l1_entries)
        .map_err(|_| invalid(crate::n_!("the QCOW2 L1 table is too large")))?;
    let mut table = Vec::with_capacity(entries);
    let mut chunk = vec![0; L1_CHUNK];
    let mut offset = layout.l1_at;
    while table.len() < entries {
        let count = (entries - table.len()).min(L1_CHUNK / 8);
        let bytes = &mut chunk[..count * 8];
        read_at(reader, len, offset, bytes)?;
        offset += bytes.len() as u64;
        for raw in bytes.as_chunks::<8>().0 {
            let entry = u64::from_be_bytes(*raw);
            if entry & L1_RESERVED != 0 {
                return Err(invalid(crate::n_!("the QCOW2 L1 table is damaged")));
            }
            let at = entry & OFFSET_MASK;
            if at != 0 {
                if !at.is_multiple_of(cluster) {
                    return Err(invalid(crate::n_!(
                        "a QCOW2 L2 table is not aligned to a cluster"
                    )));
                }
                if at.checked_add(cluster).is_none_or(|end| end > len) {
                    return Err(invalid(crate::n_!(
                        "a QCOW2 L2 table lies outside the image"
                    )));
                }
                if at < cluster || (at < l1_end && layout.l1_at < at + cluster) {
                    return Err(invalid(crate::n_!(
                        "a QCOW2 L2 table overlaps the header or the L1 table"
                    )));
                }
            }
            table.push(entry);
        }
    }
    Ok(table)
}

/// L2 tables read so far, the most recently used first, at most
/// [`L2_CACHE_BYTES`] of them (and at least one).
#[derive(Debug, Default)]
pub(super) struct L2Cache {
    tables: VecDeque<(u64, Arc<[u8]>)>,
}

/// Where the logical bytes of a QCOW2 disk are. L2 tables are read on demand,
/// each entry checked when it is used.
#[derive(Debug)]
pub(super) struct Qcow2Map {
    pub(super) layout: Layout,
    pub(super) image_len: u64,
    /// The length of the external data file, if the image has one.
    pub(super) data_len: Option<u64>,
    /// The checked L1 table (image offsets of the L2 tables, 0: none).
    pub(super) l1: Arc<[u64]>,
    pub(super) cache: Mutex<L2Cache>,
}

impl Qcow2Map {
    /// The L2 table at `at` (checked when the L1 table was read).
    fn l2_table(&self, at: u64, files: &mut dyn FileAccess) -> io::Result<Arc<[u8]>> {
        {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            let cached = cache.tables.iter().position(|(table, _)| *table == at);
            if let Some(entry) = cached.and_then(|index| cache.tables.remove(index)) {
                let table = Arc::clone(&entry.1);
                cache.tables.push_front(entry);
                return Ok(table);
            }
        }
        let table: Arc<[u8]> = Arc::from(read_cluster(&self.layout, at, files)?);
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.tables.push_front((at, Arc::clone(&table)));
        let keep = (L2_CACHE_BYTES / table.len().max(1)).max(1);
        cache.tables.truncate(keep);
        Ok(table)
    }
}

/// The cluster at `at` of image file 0 (an L2 table).
pub(super) fn read_cluster(
    layout: &Layout,
    at: u64,
    files: &mut dyn FileAccess,
) -> io::Result<Vec<u8>> {
    // A cluster: at most 2 MiB.
    let size =
        usize::try_from(layout.cluster()).map_err(|_| damaged(crate::n_!("bad QCOW2 cluster")))?;
    let mut table = vec![0; size];
    let file = files.file(0)?;
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut table).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                crate::i18n::gettext("truncated disk image"),
            )
        } else {
            error
        }
    })?;
    Ok(table)
}

/// Checks that the data cluster at `host` is aligned, after the header and
/// outside the L1 table and the L2 table `l2`, and that its first `need`
/// bytes lie inside the image of `image_len` bytes (with subclusters, QEMU
/// writes a new cluster only up to its last allocated subcluster).
pub(super) fn check_data(
    layout: &Layout,
    image_len: u64,
    host: u64,
    need: u64,
    l2: u64,
) -> io::Result<()> {
    let cluster = layout.cluster();
    if !host.is_multiple_of(cluster) {
        return Err(damaged(crate::n_!("a QCOW2 cluster is not aligned")));
    }
    if host.checked_add(need).is_none_or(|end| end > image_len) {
        return Err(damaged(crate::n_!(
            "a QCOW2 cluster lies outside the image"
        )));
    }
    let data = (host, host + cluster);
    if host < cluster || overlaps(data, layout.l1_range()) || overlaps(data, (l2, l2 + cluster)) {
        return Err(damaged(crate::n_!(
            "a QCOW2 cluster overlaps the image tables"
        )));
    }
    Ok(())
}

/// The compressed cluster of `entry` (an L2 entry of the table at `l2`): its
/// chunk, checked to start inside the image after the header and outside the
/// L1 table and the L2 table; and the range of image bytes it takes (whole
/// sectors, as its refcounts count them).
pub(super) fn compressed(
    layout: &Layout,
    image_len: u64,
    entry: u64,
    l2: u64,
) -> io::Result<(Chunk, (u64, u64))> {
    let bits = layout.cluster_bits;
    let cluster = layout.cluster();
    // Bits 0..x - 1: the byte offset; x..61: additional 512-byte sectors.
    let x = 62 - (bits - 8);
    let host = entry & ((1 << x) - 1);
    let sectors = ((entry >> x) & ((1 << (bits - 8)) - 1)) + 1;
    if host >= image_len {
        return Err(damaged(crate::n_!(
            "a compressed QCOW2 cluster lies outside the image"
        )));
    }
    let start = (host, host + 1);
    if host < cluster || overlaps(start, layout.l1_range()) || overlaps(start, (l2, l2 + cluster)) {
        return Err(damaged(crate::n_!(
            "a compressed QCOW2 cluster overlaps the image tables"
        )));
    }
    // The last compressed cluster may end inside its last sector, where
    // the image ends: read no further than the image.
    let stored = (sectors * 512 - (host & 511))
        .min(image_len - host)
        .min(MAX_STORED_CHUNK_BYTES);
    let first = host & !511;
    Ok((
        Chunk {
            file: 0,
            offset: host,
            stored,
            decoded: cluster,
            codec: layout.codec,
        },
        (first, first + sectors * 512),
    ))
}

pub(super) fn overlaps(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The extent of the data cluster at `host` holding logical byte `offset`
/// (`within` bytes into its cluster), `len` bytes of it on, of an image of
/// `image_len` bytes whose L2 table at `l2` maps it (`need`: the bytes of the
/// cluster the image must hold): in the image, or at the guest offset in the
/// external data file of `data_len` bytes (zeros past its end).
fn data_extent(
    layout: &Layout,
    (image_len, data_len): (u64, Option<u64>),
    (host, offset, within): (u64, u64, u64),
    (len, need, l2): (u64, u64, u64),
) -> io::Result<Extent> {
    let Some(data_len) = data_len else {
        check_data(layout, image_len, host, need, l2)?;
        return Ok(Extent {
            len,
            backing: Backing::Image {
                file: 0,
                offset: host + within,
            },
        });
    };
    if host != offset - within {
        return Err(damaged(crate::n_!(
            "a QCOW2 cluster is not at its place in the external data file"
        )));
    }
    if offset >= data_len {
        return Ok(Extent {
            len,
            backing: Backing::Zero,
        });
    }
    Ok(Extent {
        len: len.min(data_len - offset),
        backing: Backing::Image { file: 1, offset },
    })
}

/// The extent at logical byte `offset` of a disk with `layout` in an image of
/// `image_len` bytes (with an external data file of `data_len` bytes, when
/// `layout.data_file`) whose L1 table is `l1` (as stored or as offsets:
/// [`OFFSET_MASK`] is applied); `entry(l2, at)` reads the 8-byte L2 entry at
/// byte `at` of the L2 table at `l2` (and, for extended entries, the
/// subcluster bitmap after it; 0 otherwise). Unallocated ranges read through
/// the backing file when the image has one ([`Layout::absent`]).
pub(super) fn map_extent(
    layout: &Layout,
    (image_len, data_len): (u64, Option<u64>),
    l1: &[u64],
    offset: u64,
    entry: &mut dyn FnMut(u64, usize) -> io::Result<(u64, u64)>,
) -> io::Result<Extent> {
    let bits = layout.cluster_bits;
    let cluster = layout.cluster();
    let entry_bytes: u64 = if layout.extended { 16 } else { 8 };
    let l2_entries = cluster / entry_bytes;
    let cover = cluster * l2_entries;
    let data_len = data_len.filter(|_| layout.data_file);
    let absent = layout.absent();
    let l2_at = usize::try_from(offset / cover)
        .ok()
        .and_then(|index| l1.get(index))
        .map_or(0, |entry| entry & OFFSET_MASK);
    if l2_at == 0 {
        return Ok(Extent {
            len: cover - offset % cover,
            backing: absent,
        });
    }
    let index = (offset >> bits) % l2_entries;
    // `index * entry_bytes + entry_bytes` is at most the cluster size,
    // the length of the table.
    let at = usize::try_from(index * entry_bytes).unwrap_or(usize::MAX);
    let (entry, bitmap) = entry(l2_at, at)?;
    let within = offset % cluster;
    let cluster_start = offset - within;
    if entry & COMPRESSED != 0 {
        if layout.data_file {
            return Err(damaged(COMPRESSED_DATA_FILE_MESSAGE));
        }
        return Ok(Extent {
            len: cluster - within,
            backing: Backing::Compressed {
                chunk: compressed(layout, image_len, entry, l2_at)?.0,
                within,
            },
        });
    }
    if entry & L2_RESERVED != 0 {
        return Err(damaged(crate::n_!("a QCOW2 L2 table is damaged")));
    }
    let host = entry & OFFSET_MASK;
    // With an external data file, offset 0 with the COPIED flag is guest
    // cluster 0.
    let has_host = host != 0 || (layout.data_file && entry & COPIED != 0);
    // The image needs the cluster only as far as the disk goes.
    let need = cluster.min(layout.disk_size.saturating_sub(cluster_start));
    let files = (image_len, data_len);
    if !layout.extended {
        if entry & ZERO != 0 && !layout.zero_flag {
            return Err(damaged(crate::n_!("a QCOW2 L2 table is damaged")));
        }
        if entry & ZERO != 0 {
            return Ok(Extent {
                len: cluster - within,
                backing: Backing::Zero,
            });
        }
        if !has_host {
            return Ok(Extent {
                len: cluster - within,
                backing: absent,
            });
        }
        return data_extent(
            layout,
            files,
            (host, offset, within),
            (cluster - within, need, l2_at),
        );
    }
    if entry & ZERO != 0 {
        return Err(damaged(crate::n_!("a QCOW2 L2 table is damaged")));
    }
    // Bits 0–31: allocated subclusters; 32–63: subclusters of zeros.
    let allocated = bitmap & 0xFFFF_FFFF;
    let zeros = bitmap >> 32;
    if allocated & zeros != 0 {
        return Err(damaged(crate::n_!("a QCOW2 subcluster bitmap is damaged")));
    }
    let sub_bits = bits - 5;
    let subcluster = within >> sub_bits;
    let len = (1 << sub_bits) - within % (1 << sub_bits);
    if allocated & (1 << subcluster) == 0 {
        return Ok(Extent {
            len,
            backing: if zeros & (1 << subcluster) != 0 {
                Backing::Zero
            } else {
                absent
            },
        });
    }
    if !has_host {
        return Err(damaged(crate::n_!("a QCOW2 subcluster has no cluster")));
    }
    // The image needs the cluster up to the end of this subcluster.
    let need = need.min(within + len);
    data_extent(layout, files, (host, offset, within), (len, need, l2_at))
}

/// The 8-byte big-endian field at byte `at` of an L2 table.
pub(super) fn table_field(table: &[u8], at: usize) -> io::Result<u64> {
    at.checked_add(8)
        .and_then(|end| table.get(at..end))
        .map(|bytes| be64(bytes, 0))
        .ok_or_else(|| damaged(crate::n_!("bad QCOW2 L2 entry")))
}

impl BlockMap for Qcow2Map {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let extended = self.layout.extended;
        map_extent(
            &self.layout,
            (self.image_len, self.data_len),
            &self.l1,
            offset,
            &mut |l2, at| {
                let table = self.l2_table(l2, files)?;
                let entry = table_field(&table, at)?;
                let bitmap = if extended {
                    table_field(&table, at + 8)?
                } else {
                    0
                };
                Ok((entry, bitmap))
            },
        )
    }
}

/// The disk of the QCOW2 image `reader` of `len` bytes (locked when the
/// image is encrypted; with a [`ParentLink`] when it has a backing file),
/// whose external data file, if it has one, is next to it (`siblings`).
pub(super) fn open<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    siblings: Option<&Siblings>,
) -> Result<Disk, DiskError> {
    let layout = layout(reader, len)?;
    let link = backing_link(reader, len, &layout)?;
    let data = if layout.data_file {
        Some(open_data_file(reader, len, &layout, siblings)?)
    } else {
        None
    };
    let l1 = read_l1(reader, len, &layout)?;
    let l1: Vec<u64> = l1.into_iter().map(|entry| entry & OFFSET_MASK).collect();
    let lock: Option<Arc<dyn LockedImage>> = match (layout.crypt_method, layout.crypto_header) {
        (CRYPT_AES, _) => Some(Arc::new(AesLock::new(reader, len)?)),
        (CRYPT_LUKS, Some(header)) => Some(Arc::new(LuksLock::open(reader, header, &layout)?)),
        _ => None,
    };
    if lock.is_some() {
        refuse_compressed(reader, len, &layout, &l1)?;
    }
    let write = write_support(&layout, len);
    let data_len = data.as_ref().map(|(_, data_len)| *data_len);
    let mut disk = Disk::new(
        layout.disk_size,
        Arc::new(Qcow2Map {
            layout,
            image_len: len,
            data_len,
            l1: Arc::from(l1),
            cache: Mutex::new(L2Cache::default()),
        }),
    )
    .writable(write);
    if layout.snapshot_count > 0 {
        disk = disk.with_snapshots(Arc::new(Qcow2Snapshots {
            layout,
            image_len: len,
            data_len,
        }));
    }
    if let Some((file, ..)) = data {
        disk = disk.with_files(Arc::new(file));
    }
    if let Some(link) = link {
        disk = disk.with_parent_link(link);
    }
    Ok(match lock {
        Some(lock) => disk.locked(lock),
        None => disk,
    })
}

/// Refuses an encrypted image with compressed clusters (QEMU never writes
/// them: it cannot read them back): looks at the L2 tables of the L1 table
/// `l1` (offsets), at most [`MAX_COMPRESSED_SCAN`] bytes of them; the reader
/// refuses any compressed cluster further on when it meets one.
fn refuse_compressed<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    layout: &Layout,
    l1: &[u64],
) -> Result<(), DiskError> {
    let cluster = layout.cluster();
    let entry_bytes: u64 = if layout.extended { 16 } else { 8 };
    let cover = cluster * (cluster / entry_bytes);
    // A cluster: at most 2 MiB.
    let mut table = vec![0; usize::try_from(cluster).unwrap_or(0)];
    let mut scanned = 0;
    for (index, at) in (0_u64..).zip(l1) {
        if *at == 0 {
            continue;
        }
        if scanned >= MAX_COMPRESSED_SCAN {
            break;
        }
        scanned += cluster;
        read_at(reader, len, *at, &mut table)?;
        let entries = table.chunks_exact(usize::try_from(entry_bytes).unwrap_or(8));
        if let Some(number) = (0_u64..)
            .zip(entries)
            .find(|(_, entry)| be64(entry, 0) & COMPRESSED != 0)
            .map(|(number, _)| number)
        {
            let guest = index * cover + number * cluster;
            return Err(refusal(
                Category::Features,
                COMPRESSED_ENCRYPTED_MESSAGE,
                vec![Item::new(
                    "compressed cluster (L2 entry bit 62)",
                    format!("guest offset 0x{guest:X}"),
                )],
                layout.version,
                0,
            ));
        }
    }
    Ok(())
}

/// The encryption facts of a QCOW2 image: its crypt method and what the
/// encryption header says.
fn crypt_facts(method: &str, more: Vec<Fact>) -> Vec<Fact> {
    let mut facts = vec![Fact::new(n_!("Encryption"), method)];
    facts.extend(more);
    facts
}

/// The LUKS encryption of a QCOW2 image: a LUKS1 header in `header`, read by
/// [`crypt::luks`]. The data is encrypted with IV numbers counted from the
/// start of the image file (QEMU's `crypt_physical_offset`).
#[derive(Debug)]
struct LuksLock {
    header: Region,
    volume: Box<dyn LockedVolume>,
    facts: Vec<Fact>,
    digest: [u8; 32],
}

impl LuksLock {
    fn open<R: Read + Seek + ?Sized>(
        reader: &mut R,
        header: Region,
        layout: &Layout,
    ) -> Result<Self, DiskError> {
        let mut volume = VolumeReader::new(&mut *reader, header);
        let mut head = [0; crypt::luks::LUKS1_HEADER];
        let readable = header.len >= head.len() as u64 && volume.read_exact(&mut head).is_ok();
        let mut facts = Vec::new();
        if readable && head.starts_with(crypt::luks::MAGIC) {
            let version = u16::from_be_bytes([head[6], head[7]]);
            facts.push(Fact::new(n_!("LUKS version"), version.to_string()));
            if version == 1 {
                for (label, range) in [
                    (n_!("Cipher"), 8..40),
                    (n_!("Cipher mode"), 40..72),
                    (n_!("Hash"), 72..104),
                ] {
                    let text = String::from_utf8_lossy(&head[range]);
                    let text = text.trim_end_matches('\0');
                    if !text.is_empty() && text.len() < 32 && !text.contains(char::is_control) {
                        facts.push(Fact::new(label, text));
                    }
                }
            }
        }
        let facts = crypt_facts("LUKS (crypt_method 2)", facts);
        let with_facts = |error: DiskError| match error {
            DiskError::Refused(mut refusal) => {
                refusal.facts.extend(facts.iter().cloned());
                DiskError::Refused(refusal)
            }
            DiskError::Io(error) => DiskError::Io(error),
            DiskError::Cancelled => DiskError::Cancelled,
            // A damaged LUKS header: refused as encrypted, with what it says.
            other => Refusal {
                category: Category::Encrypted,
                message: gettext(CRYPTO_HEADER_MESSAGE),
                items: vec![Item::new("LUKS header", other.to_string())],
                facts: facts.clone(),
            }
            .into(),
        };
        if !readable || !head.starts_with(crypt::luks::MAGIC) {
            return Err(with_facts(invalid(crate::n_!(
                "the LUKS header is missing"
            ))));
        }
        if u16::from_be_bytes([head[6], head[7]]) != 1 {
            // QEMU writes LUKS1 headers only: other sector layouts would not
            // fit its clusters.
            return Err(with_facts(crypt::refused(crypt::luks::UNSUPPORTED_MESSAGE)));
        }
        let mut volume = VolumeReader::new(&mut *reader, header);
        let locked = crypt::luks::Luks
            .open(&mut volume, header.len)
            .map_err(with_facts)?;
        let mut hasher = Sha256::new();
        hasher.update(b"qcow2-luks");
        hasher.update(header.offset.to_le_bytes());
        hasher.update(header.len.to_le_bytes());
        hasher.update(layout.cluster_bits.to_le_bytes());
        hasher.update(locked.header_digest());
        Ok(Self {
            header,
            volume: locked,
            facts,
            digest: hasher.finalize().into(),
        })
    }
}

impl LockedImage for LuksLock {
    fn name(&self) -> &'static str {
        "LUKS1"
    }

    fn header_digest(&self) -> [u8; 32] {
        self.digest
    }

    fn iv_numbers(&self) -> IvNumbers {
        IvNumbers::Image
    }

    fn facts(&self) -> Vec<Fact> {
        self.facts.clone()
    }

    fn unlock(
        &self,
        _disk: &Disk,
        image: &mut dyn ReadSeek,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Decryption, UnlockError> {
        let mut volume = VolumeReader::new(image, self.header);
        let decryption = self.volume.unlock(&mut volume, password, cancel)?;
        // LUKS1: 512-byte sectors, IVs from 0 (clusters hold whole sectors).
        if decryption.sector_size != 512 || decryption.iv_unit != 512 {
            return Err(crypt::refused(crypt::luks::UNSUPPORTED_MESSAGE).into());
        }
        Ok(decryption)
    }
}

/// The legacy AES encryption of a QCOW2 image (QEMU's `qcow` encryption):
/// AES-128-CBC, `plain64` IVs of the logical 512-byte sector, the key being
/// the first 16 bytes of the password (padded with zeros). Without a key
/// check, a wrong password is told by the decrypted disk.
#[derive(Debug)]
struct AesLock {
    digest: [u8; 32],
}

impl AesLock {
    /// The lock of the image `reader` of `len` bytes: its digest covers the
    /// header cluster's fixed fields.
    fn new<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> Result<Self, DiskError> {
        let mut header = [0; V2_HEADER];
        read_at(reader, len, 0, &mut header)?;
        let mut hasher = Sha256::new();
        hasher.update(b"qcow2-aes");
        hasher.update(header);
        Ok(Self {
            digest: hasher.finalize().into(),
        })
    }
}

impl LockedImage for AesLock {
    fn name(&self) -> &'static str {
        "AES"
    }

    fn header_digest(&self) -> [u8; 32] {
        self.digest
    }

    fn iv_numbers(&self) -> IvNumbers {
        IvNumbers::Logical
    }

    fn facts(&self) -> Vec<Fact> {
        crypt_facts(
            "AES (crypt_method 1)",
            vec![Fact::new(n_!("Cipher"), "aes-cbc-plain64, 128 bits")],
        )
    }

    fn unlock(
        &self,
        disk: &Disk,
        image: &mut dyn ReadSeek,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Decryption, UnlockError> {
        if cancel.is_cancelled() {
            return Err(DiskError::Cancelled.into());
        }
        // QEMU copies the password into 16 zeroed bytes (`strlen`: up to a NUL).
        let password = password.split(|byte| *byte == 0).next().unwrap_or_default();
        let mut key = Zeroizing::new([0; 16]);
        let used = password.len().min(key.len());
        key[..used].copy_from_slice(&password[..used]);
        let spec = CipherSpec {
            mode: crypt::cipher::Mode::Cbc,
            iv: crypt::cipher::Iv::Plain64,
        };
        let decryption = Decryption {
            cipher: spec.cipher(&key[..])?,
            sector_size: 512,
            iv_unit: 512,
            iv_offset: 0,
        };
        if crypt::looks_decrypted(&disk.unlocked(decryption.clone()), image)? {
            Ok(decryption)
        } else {
            Err(UnlockError::WrongPassword)
        }
    }
}

/// The internal snapshots of a QCOW2 image: its snapshot table
/// ([`snapshot_table`]), read when they are listed, and each snapshot's L1
/// table when it is opened ([`snapshot_map`]).
#[derive(Debug)]
struct Qcow2Snapshots {
    /// The layout of the current state (the header's).
    layout: Layout,
    image_len: u64,
    /// The length of the external data file, if the image has one.
    data_len: Option<u64>,
}

impl InternalSnapshots for Qcow2Snapshots {
    fn list(&self, image: &mut dyn ReadSeek) -> Result<Vec<InternalSnapshot>, DiskError> {
        Ok(snapshot_table(image, self.image_len, &self.layout)?.0)
    }

    fn open(
        &self,
        snapshot: &InternalSnapshot,
        image: &mut dyn ReadSeek,
    ) -> Result<Arc<dyn BlockMap>, DiskError> {
        // The table again: the snapshot must be one of it, and its L1 table
        // must not overlap it.
        let (snapshots, table) = snapshot_table(image, self.image_len, &self.layout)?;
        if !snapshots.contains(snapshot) {
            return Err(invalid(crate::n_!("the disk image has no such snapshot")));
        }
        let map = snapshot_map(
            image,
            (self.image_len, self.data_len),
            &self.layout,
            snapshot,
            table,
        )?;
        Ok(Arc::new(map))
    }
}

/// A refusal of the snapshot table of an image with `layout`, with the items
/// that are wrong.
fn snapshot_refusal(layout: &Layout, message: &'static str, items: Vec<Item>) -> DiskError {
    let mut items = items;
    items.push(Item::new("nb_snapshots", layout.snapshot_count.to_string()));
    items.push(Item::new(
        "snapshots_offset",
        format!("0x{:X}", layout.snapshots_at),
    ));
    refusal(Category::Damaged, message, items, layout.version, 0)
}

/// `bytes` (an ID or a name from the image) as text: lossy UTF-8, control
/// characters replaced (folder names make them safe:
/// [`super::snapshot::folder_names`]).
fn snapshot_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect()
}

/// The snapshot table of the image `reader` of `len` bytes with `layout`:
/// its snapshots in order, and the bytes the table takes. Each entry is a
/// fixed part ([`SNAPSHOT_ENTRY`] bytes: the L1 table's offset and size, the
/// lengths of the ID, the name and the extra data, the date), the extra data
/// (version 3: at least 16 bytes, the snapshot's disk size at byte 8; without
/// it the disk has the current size), the ID and the name, padded to 8
/// bytes. Checked: at most [`MAX_SNAPSHOTS`] entries and
/// [`MAX_SNAPSHOT_TABLE_BYTES`] of table (QEMU's limit), at most
/// [`MAX_SNAPSHOT_EXTRA`] bytes of extra data per entry, the table aligned
/// to a cluster, after the header, inside the image and outside the L1
/// table. IDs and names longer than [`SNAPSHOT_NAME_BYTES`] are cut (only
/// that much is read).
pub(super) fn snapshot_table<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    layout: &Layout,
) -> Result<(Vec<InternalSnapshot>, (u64, u64)), DiskError> {
    let count = layout.snapshot_count;
    let start = layout.snapshots_at;
    if count == 0 {
        return Ok((Vec::new(), (start, start)));
    }
    if count > MAX_SNAPSHOTS {
        return Err(refusal(
            Category::Features,
            SNAPSHOT_COUNT_MESSAGE,
            vec![Item::new("nb_snapshots", count.to_string())],
            layout.version,
            0,
        ));
    }
    let cluster = layout.cluster();
    if start < cluster || !start.is_multiple_of(cluster) || start >= len {
        return Err(snapshot_refusal(
            layout,
            SNAPSHOT_TABLE_MESSAGE,
            vec![Item::named(
                "the snapshot table is not aligned to a cluster, overlaps the header or lies outside the image",
            )],
        ));
    }
    // The table ends where the image or QEMU's limit does.
    let end = len.min(start.saturating_add(MAX_SNAPSHOT_TABLE_BYTES));
    let outside = |what: &str, at: u64| {
        snapshot_refusal(
            layout,
            SNAPSHOT_TABLE_MESSAGE,
            vec![Item::new(
                format!("{what} of snapshot table entry at 0x{at:X}"),
                "lies past the end of the image or of the table",
            )],
        )
    };
    // At most MAX_SNAPSHOTS (checked above).
    let mut snapshots = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    let mut at = start;
    for _ in 0..count {
        let mut fixed = [0; SNAPSHOT_ENTRY];
        if at
            .checked_add(SNAPSHOT_ENTRY as u64)
            .is_none_or(|next| next > end)
        {
            return Err(outside("the fixed part", at));
        }
        read_at(reader, len, at, &mut fixed)?;
        let l1_at = be64(&fixed, 0);
        let l1_size = u64::from(be32(&fixed, 8));
        let id_size = u64::from(u16::from_be_bytes([fixed[12], fixed[13]]));
        let name_size = u64::from(u16::from_be_bytes([fixed[14], fixed[15]]));
        let seconds = be32(&fixed, 16);
        let fraction = be32(&fixed, 20);
        let extra_size = u64::from(be32(&fixed, 36));
        if extra_size > MAX_SNAPSHOT_EXTRA {
            return Err(snapshot_refusal(
                layout,
                SNAPSHOT_TABLE_MESSAGE,
                vec![Item::new(
                    format!("extra_data_size of snapshot table entry at 0x{at:X}"),
                    extra_size.to_string(),
                )],
            ));
        }
        let extra_at = at + SNAPSHOT_ENTRY as u64;
        let id_at = extra_at + extra_size;
        let name_at = id_at + id_size;
        // At most 40 + 1024 + 2 × 65535 bytes: no overflow. The padding of
        // the last entry may lie past the end of the image (QEMU does not
        // write it).
        if name_at + name_size > end {
            return Err(outside("the data", at));
        }
        let entry_end = (name_at + name_size).next_multiple_of(8);
        let mut size = layout.disk_size;
        if extra_size >= 16 {
            let mut field = [0; 8];
            read_at(reader, len, extra_at + 8, &mut field)?;
            size = u64::from_be_bytes(field);
        }
        let mut text = |offset: u64, bytes: u64| -> Result<String, DiskError> {
            // At most SNAPSHOT_NAME_BYTES.
            let mut buffer = vec![0; usize::try_from(bytes.min(SNAPSHOT_NAME_BYTES)).unwrap_or(0)];
            read_at(reader, len, offset, &mut buffer)?;
            Ok(snapshot_text(&buffer))
        };
        let id = text(id_at, id_size)?;
        let name = text(name_at, name_size)?;
        // A date with a bad fraction keeps its seconds.
        let nanos = if fraction < 1_000_000_000 {
            fraction
        } else {
            0
        };
        let date =
            std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(u64::from(seconds), nanos));
        snapshots.push(InternalSnapshot {
            id,
            name,
            date,
            size,
            table: (l1_at, l1_size),
        });
        at = entry_end;
    }
    let table = (start, at);
    if overlaps(table, layout.l1_range()) {
        return Err(snapshot_refusal(
            layout,
            SNAPSHOT_TABLE_MESSAGE,
            vec![Item::named("the snapshot table overlaps the L1 table")],
        ));
    }
    Ok((snapshots, table))
}

/// The map of `snapshot` of the image (`image_len` bytes, with an external
/// data file of `data_len` bytes if it has one) whose current state has
/// `layout` and whose snapshot table takes `table`: the current layout with
/// the snapshot's L1 table and disk size. Checked: the L1 table has at most
/// [`MAX_L1_ENTRIES`] entries, lies inside the image, aligned to a cluster,
/// after the header and outside the current L1 table and the snapshot
/// table; only the entries the snapshot's disk needs are read (and checked
/// like the current ones: [`read_l1`]); a shorter table leaves the rest of
/// the disk unallocated, reading through the backing file as unallocated
/// clusters do.
fn snapshot_map<R: Read + Seek + ?Sized>(
    reader: &mut R,
    (image_len, data_len): (u64, Option<u64>),
    layout: &Layout,
    snapshot: &InternalSnapshot,
    table: (u64, u64),
) -> Result<Qcow2Map, DiskError> {
    let (l1_at, l1_size) = snapshot.table;
    let items = || {
        vec![
            Item::new("snapshot ID", snapshot.id.clone()),
            Item::new("l1_table_offset", format!("0x{l1_at:X}")),
            Item::new("l1_size", l1_size.to_string()),
            Item::new("disk_size", snapshot.size.to_string()),
        ]
    };
    let damaged = || {
        refusal(
            Category::Damaged,
            SNAPSHOT_L1_MESSAGE,
            items(),
            layout.version,
            0,
        )
    };
    let cluster = layout.cluster();
    let cover_bits = 2 * layout.cluster_bits - if layout.extended { 4 } else { 3 };
    let needed = snapshot.size.div_ceil(1 << cover_bits);
    if l1_size > MAX_L1_ENTRIES || needed > MAX_L1_ENTRIES {
        return Err(damaged());
    }
    if l1_size > 0 {
        let range = (l1_at, l1_at.saturating_add(l1_size * 8));
        let placed = l1_at >= cluster
            && l1_at.is_multiple_of(cluster)
            && range.1 <= image_len
            && !overlaps(range, layout.l1_range())
            && !overlaps(range, table);
        if !placed {
            return Err(damaged());
        }
    }
    let snapshot_layout = Layout {
        l1_at,
        l1_entries: needed.min(l1_size),
        disk_size: snapshot.size,
        ..*layout
    };
    let l1 = read_l1(reader, image_len, &snapshot_layout).map_err(|error| match error {
        DiskError::Invalid(reason) => {
            let mut items = items();
            items.push(Item::new("L1 table", gettext(&reason)));
            refusal(
                Category::Damaged,
                SNAPSHOT_L1_MESSAGE,
                items,
                layout.version,
                0,
            )
        }
        other => other,
    })?;
    let l1: Vec<u64> = l1.into_iter().map(|entry| entry & OFFSET_MASK).collect();
    Ok(Qcow2Map {
        layout: snapshot_layout,
        image_len,
        data_len,
        l1: Arc::from(l1),
        cache: Mutex::new(L2Cache::default()),
    })
}

/// QCOW2 images: the magic `QFI\xfb` at the start.
pub(super) struct Qcow2Container;

impl Container for Qcow2Container {
    fn kind(&self) -> &'static str {
        "archive/qcow2"
    }

    fn label(&self) -> &'static str {
        n_!("QCOW2 disk image")
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".qcow2", ".qcow"]
    }

    fn probe(&self, probe: &ContainerProbe<'_>) -> bool {
        is_header(probe.head)
    }

    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
        open(input.image, input.len, input.siblings)
    }
}

#[cfg(test)]
#[path = "qcow2_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "qcow2_crypt_tests.rs"]
mod crypt_tests;

#[cfg(test)]
#[path = "qcow2_chain_tests.rs"]
mod chain_tests;

#[cfg(test)]
#[path = "qcow2_snapshot_tests.rs"]
mod snapshot_tests;
