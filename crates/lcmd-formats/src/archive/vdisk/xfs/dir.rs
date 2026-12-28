//! XFS folders: short ones in their inode, all others as folder blocks (one
//! or more blocks of the file system) at the start of the folder's data. The
//! hash index behind them (leaf, node and free space blocks from 32 GiB on)
//! only speeds up lookups and is not read. A folder of a single block ends
//! with its own index.
use super::super::{DiskError, be32, be64, invalid};
use super::inode::Inode;
use super::superblock::{SelfFields, Superblock};

/// Where the index of a folder starts in its data: folder blocks end before.
pub(super) const INDEX_AT: u64 = 32 << 30;

/// One entry of a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirEntry {
    pub inode: u64,
    pub name: Vec<u8>,
}

/// The headers of folder blocks, versions 4 and 5.
const HEADER: usize = 16;
const HEADER5: usize = 64;
const SELF: SelfFields = SelfFields {
    crc: 4,
    block: 8,
    uuid: 24,
    owner: 40,
};
/// The tag of unused space.
const FREE: u16 = 0xFFFF;

pub(super) fn damaged() -> DiskError {
    invalid(crate::n_!("an XFS folder is damaged"))
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// The entries of the folder `folder`, kept in its inode.
pub(super) fn parse_short(sb: &Superblock, folder: &Inode) -> Result<Vec<DirEntry>, DiskError> {
    let data = usize::try_from(folder.size)
        .ok()
        .and_then(|size| folder.data.bytes.get(..size))
        .filter(|data| data.len() >= 6)
        .ok_or_else(damaged)?;
    let count = usize::from(data[0]);
    // Inode numbers have 8 bytes when one of them needs more than 4.
    let number_len = if data[1] == 0 { 4 } else { 8 };
    let mut found = Vec::with_capacity(count);
    // The number of the parent comes first.
    let mut at = 2 + number_len;
    for _ in 0..count {
        let name_len = usize::from(*data.get(at).ok_or_else(damaged)?);
        // After the length and an offset of two bytes.
        let name = data.get(at + 3..at + 3 + name_len).ok_or_else(damaged)?;
        at += 3 + name_len + usize::from(sb.ftype);
        let number = data.get(at..at + number_len).ok_or_else(damaged)?;
        at += number_len;
        found.push(DirEntry {
            inode: if number_len == 4 {
                u64::from(be32(number, 0))
            } else {
                be64(number, 0)
            },
            name: name.to_vec(),
        });
    }
    Ok(found)
}

/// Adds the entries of the folder block `data` (read from `block`) of the
/// folder `owner` to `found`; `single` when the folder has only this one.
pub(super) fn parse_block(
    sb: &Superblock,
    data: &[u8],
    block: u64,
    owner: u64,
    single: bool,
    found: &mut Vec<DirEntry>,
) -> Result<(), DiskError> {
    let (header, magics) = if sb.v5 {
        (HEADER5, [b"XDB3", b"XDD3"])
    } else {
        (HEADER, [b"XD2B", b"XD2D"])
    };
    let indexed = data.starts_with(magics[0]);
    if data.len() < 512 || (!indexed && !data.starts_with(magics[1])) || (indexed && !single) {
        return Err(damaged());
    }
    if sb.v5 {
        sb.verify(data, &SELF, "folder block", block, owner)?;
    }
    let end = if indexed {
        // The index: a hash and an address for each entry, then their count.
        let tail = data.len() - 8;
        usize::try_from(be32(data, tail))
            .ok()
            .and_then(|count| count.checked_mul(8))
            .and_then(|index| tail.checked_sub(index))
            .filter(|end| *end >= header)
            .ok_or_else(damaged)?
    } else {
        data.len()
    };
    let area = &data[..end];
    let mut at = header;
    while at < end {
        // Every record is a multiple of 8 bytes and ends with its own place.
        let len = if area.len() < at + 16 {
            // Unused space of 8 bytes at the end.
            if area.len() < at + 8 || be16(area, at) != FREE {
                return Err(damaged());
            }
            usize::from(be16(area, at + 2))
        } else if be16(area, at) == FREE {
            usize::from(be16(area, at + 2))
        } else {
            let name_len = usize::from(area[at + 8]);
            let name = area.get(at + 9..at + 9 + name_len).ok_or_else(damaged)?;
            found.push(DirEntry {
                inode: be64(area, at),
                name: name.to_vec(),
            });
            (9 + name_len + usize::from(sb.ftype) + 2).next_multiple_of(8)
        };
        let next = at + len;
        if len < 8 || len % 8 != 0 || next > end || usize::from(be16(area, next - 2)) != at {
            return Err(damaged());
        }
        at = next;
    }
    Ok(())
}
