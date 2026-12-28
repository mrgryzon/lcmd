//! Extended attributes: a table of (place, count) entries that inodes index,
//! and the names and values they point to (a value shared by several files is
//! stored once and referred to). Read only for one file at a time.
use crate::n_;
use crate::vfs::ReadSeek;

use super::Shared;
use super::metadata::Cursor;
use crate::archive::vdisk::{
    DiskError, Extended, MAX_XATTR_BYTES, invalid, le16, le32, le64, read_at,
};

/// In the type of an attribute: the value is a reference to where it lies.
const VALUE_ELSEWHERE: u16 = 0x0100;
/// Most attributes looked at for one file (Linux lists at most 64 KiB of
/// names).
const MAX_ATTRIBUTES: u32 = 4096;

fn damaged() -> DiskError {
    invalid(n_!(
        "the extended attributes of the SquashFS image are damaged"
    ))
}

impl Shared {
    /// The attributes of the entry `index` of the table. One of a namespace
    /// Linux does not know is left out, as Linux does; one that does not fit
    /// [`MAX_XATTR_BYTES`] with the others is named as left out.
    pub fn xattrs(&self, image: &mut dyn ReadSeek, index: u32) -> Result<Extended, DiskError> {
        let mut extended = Extended::default();
        // An image made without attributes has none, whatever inodes say.
        let Some(table) = self.sb.xattr_table else {
            return Ok(extended);
        };
        let mut header = [0; 16];
        read_at(image, self.sb.bytes_used, table, &mut header)?;
        let start = le64(&header, 0);
        if index >= le32(&header, 8) || start >= table {
            return Err(damaged());
        }
        let entry: [u8; 16] = self
            .metadata
            .indexed(image, table + 16, index, 16)?
            .take(&self.metadata, image)?;
        let count = le32(&entry, 8);
        if count > MAX_ATTRIBUTES {
            return Err(damaged());
        }
        let mut cursor = self.xattr_cursor(image, start, table, le64(&entry, 0))?;
        let mut bytes = 0;
        for _ in 0..count {
            let entry: [u8; 4] = cursor.take(&self.metadata, image)?;
            let kind = le16(&entry, 0);
            let mut name = vec![0; usize::from(le16(&entry, 2))];
            cursor.read(&self.metadata, image, &mut name)?;
            let value = if kind & VALUE_ELSEWHERE == 0 {
                self.xattr_value(image, &mut cursor)?
            } else {
                let place = self.xattr_value(image, &mut cursor)?;
                if place.len() != 8 {
                    return Err(damaged());
                }
                let mut at = self.xattr_cursor(image, start, table, le64(&place, 0))?;
                self.xattr_value(image, &mut at)?
            };
            let prefix = match kind & 0xFF {
                0 => "user.",
                1 => "trusted.",
                2 => "security.",
                _ => continue,
            };
            let name = format!("{prefix}{}", String::from_utf8_lossy(&name));
            bytes += name.len() + value.len();
            if bytes > MAX_XATTR_BYTES || extended.xattrs().iter().any(|xattr| xattr.name == name) {
                bytes -= name.len() + value.len();
                extended.omit_xattr(&name);
            } else {
                extended.add_xattr(name, value)?;
            }
        }
        Ok(extended)
    }

    /// A cursor at `reference` (a metadata block of the names and values,
    /// which lie from `start` to `table`, and the offset in it).
    fn xattr_cursor(
        &self,
        image: &mut dyn ReadSeek,
        start: u64,
        table: u64,
        reference: u64,
    ) -> Result<Cursor, DiskError> {
        let at = start.checked_add(reference >> 16).ok_or_else(damaged)?;
        let offset = usize::from(u16::try_from(reference & 0xFFFF).unwrap_or(u16::MAX));
        self.metadata.cursor(image, at, offset, table)
    }

    /// The value at `cursor`: its length and its bytes.
    fn xattr_value(
        &self,
        image: &mut dyn ReadSeek,
        cursor: &mut Cursor,
    ) -> Result<Vec<u8>, DiskError> {
        let size = le32(&cursor.take::<4>(&self.metadata, image)?, 0);
        let size = usize::try_from(size)
            .ok()
            .filter(|size| *size <= MAX_XATTR_BYTES)
            .ok_or_else(damaged)?;
        let mut value = vec![0; size];
        cursor.read(&self.metadata, image, &mut value)?;
        Ok(value)
    }
}
