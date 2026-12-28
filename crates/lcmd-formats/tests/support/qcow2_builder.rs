//! A minimal QCOW2 writer for tests: a raw disk as a version 2 or 3 image
//! with clusters of any size, optionally compressed (by a compressor the test
//! passes), with extended L2 entries, or with zero clusters that still hold
//! data. It records where it put each structure, so tests can corrupt
//! specific fields. No refcount table is written (readers do not need one).
//!
//! Only std is used: the file is included by the core unit tests and the app's
//! GUI tests.
#![allow(dead_code, clippy::all, clippy::pedantic)]

/// What the image looks like.
#[derive(Clone, Copy)]
pub struct Qcow2 {
    pub version: u32,
    pub cluster_bits: u32,
    /// Extended L2 entries (version 3): subclusters of zeros are marked as
    /// such and filled with 0xEE in the image.
    pub extended_l2: bool,
    /// Compress every cluster with this function; the compression type field
    /// says `compression_type` (0: deflate, 1: zstd).
    pub compress: Option<fn(&[u8]) -> Vec<u8>>,
    pub compression_type: u8,
    /// Version 3: clusters of zeros are allocated, filled with 0xEE and marked
    /// with the zero flag (instead of being left unallocated).
    pub zero_flag: bool,
}

impl Default for Qcow2 {
    fn default() -> Self {
        Self {
            version: 3,
            cluster_bits: 16,
            extended_l2: false,
            compress: None,
            compression_type: 0,
            zero_flag: false,
        }
    }
}

/// A built image and where its structures are.
#[derive(Clone, Debug)]
pub struct BuiltQcow2 {
    pub bytes: Vec<u8>,
    pub cluster: usize,
    pub l1: usize,
    pub l1_entries: usize,
    /// Offsets of the L2 tables, in L1 order.
    pub l2: Vec<usize>,
    /// Offsets of the data (or compressed data) of the allocated clusters.
    pub data: Vec<usize>,
}

pub const QCOW2_ZERO: u64 = 1;
pub const QCOW2_COMPRESSED: u64 = 1 << 62;
pub const QCOW2_COPIED: u64 = 1 << 63;

/// The header (cluster 0) of an image of `size` bytes.
pub fn qcow2_header(
    version: u32,
    cluster_bits: u32,
    size: u64,
    l1_entries: u32,
    l1_at: u64,
) -> Vec<u8> {
    let mut header = vec![0_u8; 1 << cluster_bits];
    header[..4].copy_from_slice(b"QFI\xfb");
    header[4..8].copy_from_slice(&version.to_be_bytes());
    header[20..24].copy_from_slice(&cluster_bits.to_be_bytes());
    header[24..32].copy_from_slice(&size.to_be_bytes());
    header[36..40].copy_from_slice(&l1_entries.to_be_bytes());
    header[40..48].copy_from_slice(&l1_at.to_be_bytes());
    if version >= 3 {
        header[96..100].copy_from_slice(&4_u32.to_be_bytes());
        header[100..104].copy_from_slice(&112_u32.to_be_bytes());
    }
    header
}

impl Qcow2 {
    /// The image of `disk`.
    pub fn build(&self, disk: &[u8]) -> BuiltQcow2 {
        let bits = self.cluster_bits;
        let cluster = 1_usize << bits;
        let entry_bytes = if self.extended_l2 { 16 } else { 8 };
        let l2_entries = cluster / entry_bytes;
        let clusters = disk.len().div_ceil(cluster);
        let l1_entries = clusters.div_ceil(l2_entries);
        let l1_at = cluster;
        let mut bytes = qcow2_header(
            self.version,
            bits,
            disk.len() as u64,
            l1_entries as u32,
            l1_at as u64,
        );
        if self.version >= 3 {
            let mut incompatible = 0_u64;
            if self.compression_type != 0 {
                incompatible |= 1 << 3;
            }
            if self.extended_l2 {
                incompatible |= 1 << 4;
            }
            bytes[72..80].copy_from_slice(&incompatible.to_be_bytes());
            bytes[104] = self.compression_type;
        }
        bytes.resize(l1_at + (l1_entries * 8).next_multiple_of(cluster), 0);
        let mut l2 = Vec::new();
        let mut data = Vec::new();
        for l1_index in 0..l1_entries {
            let first = l1_index * l2_entries;
            let last = clusters.min(first + l2_entries);
            let chunk = |index: usize| {
                let mut chunk =
                    disk[index * cluster..disk.len().min((index + 1) * cluster)].to_vec();
                chunk.resize(cluster, 0);
                chunk
            };
            let any = (first..last).any(|index| chunk(index).iter().any(|byte| *byte != 0));
            if !any && !self.zero_flag {
                continue;
            }
            let table_at = bytes.len();
            l2.push(table_at);
            bytes.resize(table_at + cluster, 0);
            let entry = (table_at as u64) | QCOW2_COPIED;
            bytes[l1_at + l1_index * 8..l1_at + l1_index * 8 + 8]
                .copy_from_slice(&entry.to_be_bytes());
            for index in first..last {
                let content = chunk(index);
                let zeros = content.iter().all(|byte| *byte == 0);
                let slot = table_at + (index - first) * entry_bytes;
                let (entry, bitmap) = if zeros && !self.zero_flag {
                    (0, 0)
                } else if zeros && self.extended_l2 {
                    // Extended entries mark zeros in the bitmap only.
                    (0, 0xFFFF_FFFF << 32)
                } else if zeros {
                    let at = bytes.len();
                    data.push(at);
                    bytes.resize(at + cluster, 0xEE);
                    (at as u64 | QCOW2_COPIED | QCOW2_ZERO, 0)
                } else if let Some(compress) = self.compress {
                    // Packed byte after byte, as QEMU does.
                    let packed = compress(&content);
                    let at = bytes.len();
                    data.push(at);
                    bytes.extend_from_slice(&packed);
                    let x = 62 - (bits - 8);
                    let sectors = ((at + packed.len() - 1) >> 9) - (at >> 9);
                    ((at as u64) | ((sectors as u64) << x) | QCOW2_COMPRESSED, 0)
                } else if self.extended_l2 {
                    let at = bytes.len();
                    data.push(at);
                    let sub = cluster / 32;
                    let mut bitmap = 0_u64;
                    for part in 0..32 {
                        let piece = &content[part * sub..(part + 1) * sub];
                        if piece.iter().all(|byte| *byte == 0) {
                            bytes.extend(std::iter::repeat_n(0xEE, sub));
                            bitmap |= 1 << (32 + part);
                        } else {
                            bytes.extend_from_slice(piece);
                            bitmap |= 1 << part;
                        }
                    }
                    (at as u64 | QCOW2_COPIED, bitmap)
                } else {
                    let at = bytes.len();
                    data.push(at);
                    bytes.extend_from_slice(&content);
                    (at as u64 | QCOW2_COPIED, 0)
                };
                bytes[slot..slot + 8].copy_from_slice(&entry.to_be_bytes());
                if self.extended_l2 {
                    bytes[slot + 8..slot + 16].copy_from_slice(&bitmap.to_be_bytes());
                }
                if self.compress.is_some() || bytes.len() % cluster == 0 {
                    continue;
                }
                bytes.resize(bytes.len().next_multiple_of(cluster), 0);
            }
            // The next table starts on a cluster.
            bytes.resize(bytes.len().next_multiple_of(cluster), 0);
        }
        BuiltQcow2 {
            bytes,
            cluster,
            l1: l1_at,
            l1_entries,
            l2,
            data,
        }
    }
}

/// The header and L1 table of an image of `size` bytes with no data at all:
/// a huge sparse disk in a tiny file.
pub fn qcow2_sparse(size: u64, cluster_bits: u32) -> Vec<u8> {
    let cover = 1_u64 << (2 * cluster_bits - 3);
    let l1_entries = size.div_ceil(cover) as usize;
    let cluster = 1_usize << cluster_bits;
    let mut bytes = qcow2_header(3, cluster_bits, size, l1_entries as u32, cluster as u64);
    bytes.resize(cluster + (l1_entries * 8).next_multiple_of(cluster), 0);
    bytes
}
