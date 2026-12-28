//! A QCOW2 consistency check for tests, like `qemu-img check` (for images
//! without bitmaps): every cluster's refcount against the references to it
//! (the header, the LUKS header of an encrypted image, the L1 table, the
//! refcount table, refcount blocks, the snapshot table and the snapshots' L1
//! tables, and L2 tables,
//! data and compressed clusters counted once for every L1 table that reaches
//! them, as QEMU counts them), and the COPIED flags of the active L1 and L2
//! tables against the refcounts. Extended L2 entries (16 bytes) are read too.
//! In images with an external data file, data clusters are not counted (they
//! lie in the data file): their L2 entries must point to their guest offset.
//! A refcount below the references, a reference past the end of the image or
//! a wrong COPIED flag is an error; a refcount above them is a leak (what an
//! interrupted write may leave).
//!
//! Only std is used: the file is included by the core unit tests and the
//! integration tests.
#![allow(dead_code, clippy::all, clippy::pedantic)]

use std::collections::BTreeMap;

const OFFSET_MASK: u64 = 0x00FF_FFFF_FFFF_FE00;
const COPIED: u64 = 1 << 63;
const COMPRESSED: u64 = 1 << 62;
const EXTENDED_L2: u64 = 1 << 4;
const EXTERNAL_DATA: u64 = 1 << 2;

/// What the check found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Check {
    pub errors: Vec<String>,
    /// Clusters whose refcount is above their references.
    pub leaks: u64,
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn field(image: &[u8], at: u64) -> Option<u64> {
    let at = usize::try_from(at).ok()?;
    image.get(at..at + 8).map(|bytes| be64(bytes, 0))
}

/// Refcount `index` of the block at `block` with `bits`-bit entries.
fn refcount(image: &[u8], block: u64, index: u64, bits: u64) -> Option<u64> {
    let bit = index * bits;
    let at = usize::try_from(block + bit / 8).ok()?;
    if bits < 8 {
        let byte = *image.get(at)?;
        return Some(u64::from(byte >> (bit % 8)) & ((1 << bits) - 1));
    }
    let width = (bits / 8) as usize;
    let bytes = image.get(at..at + width)?;
    Some(
        bytes
            .iter()
            .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte)),
    )
}

/// Checks the QCOW2 image `image`.
pub fn check(image: &[u8]) -> Check {
    let mut result = Check::default();
    let version = be32(image, 4);
    let cluster_bits = be32(image, 20);
    let cluster = 1_u64 << cluster_bits;
    let disk_size = be64(image, 24);
    let l1_size = u64::from(be32(image, 36));
    let l1_at = be64(image, 40);
    let table_at = be64(image, 48);
    let table_clusters = u64::from(be32(image, 56));
    let order = if version >= 3 { be32(image, 96) } else { 4 };
    let bits = 1_u64 << order;
    let per_block = cluster * 8 / bits;
    let len = image.len() as u64;
    let file_clusters = len.div_ceil(cluster);
    // References per cluster index.
    let mut refs: BTreeMap<u64, u64> = BTreeMap::new();
    let add = |start: u64, bytes: u64, refs: &mut BTreeMap<u64, u64>| {
        let mut index = start / cluster;
        while index * cluster < start + bytes {
            *refs.entry(index).or_default() += 1;
            index += 1;
        }
    };
    add(0, cluster, &mut refs);
    // The full disk encryption header extension: the LUKS header's clusters.
    let mut extension = if version >= 3 {
        u64::from(be32(image, 100))
    } else {
        72
    };
    while let (Some(kind), Some(size)) = (
        usize::try_from(extension)
            .ok()
            .and_then(|at| image.get(at..at + 4)),
        usize::try_from(extension + 4)
            .ok()
            .and_then(|at| image.get(at..at + 4)),
    ) {
        let (kind, size) = (be32(kind, 0), u64::from(be32(size, 0)));
        if kind == 0 || extension + 8 + size > cluster {
            break;
        }
        if kind == 0x0537_BE77 && size >= 16 {
            let offset = field(image, extension + 8).unwrap_or(0);
            let length = field(image, extension + 16).unwrap_or(0);
            add(offset, length, &mut refs);
        }
        extension += 8 + size.next_multiple_of(8);
    }
    add(l1_at, l1_size * 8, &mut refs);
    add(table_at, table_clusters * cluster, &mut refs);
    let entries = table_clusters * cluster / 8;
    let mut blocks = Vec::new();
    for slot in 0..entries {
        let block = field(image, table_at + slot * 8).unwrap_or(0);
        blocks.push(block);
        if block != 0 {
            add(block, cluster, &mut refs);
        }
    }
    let get = |index: u64| -> u64 {
        let slot = (index / per_block) as usize;
        match blocks.get(slot) {
            Some(&block) if block != 0 => {
                refcount(image, block, index % per_block, bits).unwrap_or(0)
            }
            _ => 0,
        }
    };
    let incompatible = if version >= 3 { be64(image, 72) } else { 0 };
    let entry_bytes = if incompatible & EXTENDED_L2 != 0 {
        16
    } else {
        8
    };
    let data_file = incompatible & EXTERNAL_DATA != 0;
    let cover = cluster * (cluster / entry_bytes);
    let l1_needed = disk_size.div_ceil(cover);
    let x = 62 - (cluster_bits - 8);
    // The active L1 table, then each snapshot's (its table counted too).
    let mut l1_tables = vec![(l1_at, l1_size, true)];
    let snapshots = be32(image, 60);
    let mut at = be64(image, 64);
    let table_start = at;
    for _ in 0..snapshots {
        let Some(head) = usize::try_from(at)
            .ok()
            .and_then(|at| image.get(at..at + 40))
        else {
            result
                .errors
                .push(format!("snapshot entry at {at:#x} outside the image"));
            break;
        };
        let (offset, size) = (be64(head, 0), u64::from(be32(head, 8)));
        let id = u64::from(u16::from_be_bytes([head[12], head[13]]));
        let name = u64::from(u16::from_be_bytes([head[14], head[15]]));
        let extra = u64::from(be32(head, 36));
        add(offset, size * 8, &mut refs);
        l1_tables.push((offset, size, false));
        at = (at + 40 + extra + id + name).next_multiple_of(8);
    }
    if snapshots > 0 {
        add(table_start, at - table_start, &mut refs);
    }
    let mut copied = Vec::new();
    for (l1_at, l1_size, active) in l1_tables {
        for slot in 0..l1_size {
            let entry = field(image, l1_at + slot * 8).unwrap_or(0);
            let l2 = entry & OFFSET_MASK;
            if l2 == 0 {
                continue;
            }
            if active && slot >= l1_needed {
                result
                    .errors
                    .push(format!("L1 entry {slot} beyond the disk"));
            }
            add(l2, cluster, &mut refs);
            if active {
                copied.push((format!("L1 entry {slot}"), l2, entry & COPIED != 0));
            }
            for index in 0..cluster / entry_bytes {
                let entry = field(image, l2 + index * entry_bytes).unwrap_or(0);
                if entry & COMPRESSED != 0 {
                    let host = entry & ((1 << x) - 1);
                    let sectors = ((entry >> x) & ((1 << (cluster_bits - 8)) - 1)) + 1;
                    add(host & !511, sectors * 512, &mut refs);
                    continue;
                }
                let host = entry & OFFSET_MASK;
                if data_file {
                    let guest = slot * cover + index * cluster;
                    if (host != 0 || entry & COPIED != 0) && host != guest {
                        result.errors.push(format!(
                            "L2 {l2:#x} entry {index}: data file offset {host:#x}, guest {guest:#x}"
                        ));
                    }
                    continue;
                }
                if host != 0 {
                    add(host, cluster, &mut refs);
                    if active {
                        copied.push((
                            format!("L2 {l2:#x} entry {index}"),
                            host,
                            entry & COPIED != 0,
                        ));
                    }
                }
            }
        }
    }
    let last = refs.keys().next_back().copied().unwrap_or(0);
    for index in 0..=(last.max(file_clusters.saturating_sub(1))) {
        let count = get(index);
        let wanted = refs.get(&index).copied().unwrap_or(0);
        if wanted > 0 && index >= file_clusters {
            result.errors.push(format!(
                "cluster {index} is referenced past the end of the image"
            ));
        }
        if count < wanted {
            result.errors.push(format!(
                "cluster {index}: refcount {count}, {wanted} references"
            ));
        } else if count > wanted {
            result.leaks += 1;
        }
    }
    for (what, host, flag) in copied {
        let count = get(host / cluster);
        if flag != (count == 1) {
            result
                .errors
                .push(format!("{what}: COPIED is {flag}, refcount {count}"));
        }
    }
    result
}
