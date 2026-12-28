//! lcmd's own read-only NTFS reader: what the NTFS driver
//! ([`super::ntfs_fs`]) needs of the on-disk format, and no more.
//!
//! - [`boot`]: the boot sector and the geometry of the volume (sector,
//!   cluster and record sizes; the volume and the master file table inside
//!   the image);
//! - [`record`]: file records (update sequence fixups, header sizes,
//!   attribute headers, data runs inside the volume) and their attributes
//!   (resident values, names, the sizes of non-resident ones);
//! - [`runs`]: data runs (mapping pairs) and the extents of a stream;
//! - [`reparse`]: reparse points (links, special files, and what else a
//!   reparse point makes of a file);
//! - [`list`]: attribute lists, for files whose attributes fill more than one
//!   record;
//! - [`lznt1`] and [`compressed`]: files compressed by NTFS (LZNT1), read one
//!   compression unit at a time;
//! - [`wof`], with [`xpress`], [`lzx`] and their [`huffman`] codes: files
//!   compressed by Windows (WOF: XPRESS4K, XPRESS8K, XPRESS16K, LZX), read
//!   one chunk at a time from their `WofCompressedData` stream;
//! - [`dedup`]: files of volumes deduplicated by Windows Server, read one
//!   chunk at a time from the chunk store of the volume (stream maps, data
//!   containers, chunks compressed with plain LZ77, [`lz77`]);
//! - [`efs`]: the `$EFS` stream of files encrypted with EFS (who they are
//!   encrypted for, and their key encrypted for each), read to decrypt them
//!   one 512-byte block at a time with a certificate the user gave;
//! - [`volume`]: reading metadata through a small cache, mapping the master
//!   file table (also when its runs continue in extension records) and
//!   reading attribute values;
//! - [`logfile`] and [`redo`]: the log (`$LogFile`) of a volume that was not
//!   unmounted cleanly, replayed in memory into an overlay the reader lays
//!   over the volume.
//!
//! Folder indexes (`$I30`: `$INDEX_ROOT`, `$INDEX_ALLOCATION`) and `$UpCase`
//! are not read: the driver builds the tree from the parent references of the
//! file names, in one pass over the master file table.
//!
//! The volume is hostile input. Every size is bounded before anything is
//! allocated (records at most 32 KiB, attribute lists 256 KiB, any other
//! metadata read 1 MiB, at most 4096 attributes and 256 extension records of
//! a file, 2^20 data runs of a stream, compression units of 1 MiB, WOF
//! chunks of 32 KiB, whose tables are read two entries at a time,
//! deduplicated chunks of 256 KiB, whose stream maps are read an entry at a
//! time), all
//! arithmetic on values read from the volume is checked, every read stays
//! inside the volume and nothing panics: a damaged structure is an error that
//! says what is wrong.
mod boot;
mod compressed;
mod dedup;
mod efs;
mod huffman;
mod list;
mod logfile;
mod lz77;
mod lznt1;
mod lzx;
mod record;
mod redo;
mod reparse;
mod runs;
mod volume;
mod wof;
mod xpress;

#[cfg(test)]
mod test_codec;

#[cfg(test)]
mod tests;

pub(super) use boot::{BOOT_SECTOR_LEN, Geometry, check_boot_sector, mft_offset};
pub(super) use compressed::{CompressedStream, MAX_UNIT};
pub(super) use dedup::{
    BAD_CONTAINER, Container as DedupContainer, DedupStream, Kind as DedupKind, MISSING_CONTAINER,
    MISSING_STORE, Pointer as DedupPointer, Store as DedupStore,
};
pub(super) use efs::{
    DAMAGED as EFS_DAMAGED, EFS_NAME, MAX_EFS, Unwrapped as EfsKey, parse as parse_efs,
    unwrap as unwrap_efs,
};
pub(super) use list::{MAX_ATTRIBUTE_LIST, list_entries};
pub(super) use logfile::{LogState, replay as replay_log};
#[cfg(test)]
pub(super) use lznt1::tests::compress as lznt1_compress;
#[cfg(test)]
pub(super) use record::check_record;
pub(super) use record::{Attribute, FileRecord};
pub(super) use redo::{Overlay, Patched};
pub(super) use reparse::{Reparse, cloud_note};
pub(super) use runs::{Extent, append_extents, decode_runs, zero_past};
pub(super) use volume::{MAX_EXTENSION_RECORDS, MftMap, Volume};
pub(super) use wof::{STREAM as WOF_STREAM, WofAlgorithm, WofStream};

/// Attribute types.
pub(super) const STANDARD_INFORMATION: u32 = 0x10;
pub(super) const ATTRIBUTE_LIST: u32 = 0x20;
pub(super) const FILE_NAME: u32 = 0x30;
pub(super) const VOLUME_NAME: u32 = 0x60;
pub(super) const VOLUME_INFORMATION: u32 = 0x70;
pub(super) const DATA: u32 = 0x80;
pub(super) const REPARSE_POINT: u32 = 0xC0;
pub(super) const LOGGED_UTILITY_STREAM: u32 = 0x100;
/// A UTF-16 name as stored, with replacement characters for unpaired
/// surrogates (an odd last byte is left out).
pub(super) fn utf16(bytes: &[u8]) -> String {
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit));
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// The marker after the last attribute of a record.
pub(super) const END: u32 = 0xFFFF_FFFF;
