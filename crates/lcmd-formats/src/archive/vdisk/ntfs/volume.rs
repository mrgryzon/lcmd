//! Reading the volume: metadata through a small cache, the master file table
//! through its own data runs, and attribute values.
use std::borrow::Cow;
use std::io::{self, SeekFrom};

use crate::vfs::ReadSeek;

use super::super::{DiskError, invalid};
use super::boot::Geometry;
use super::list::{MAX_ATTRIBUTE_LIST, list_entries};
use super::record::{Attribute, FileRecord};
use super::runs::{Extent, MAX_EXTENTS, decode_runs};
use super::{ATTRIBUTE_LIST, DATA};

/// Bytes of a metadata read window and the windows kept.
const WINDOW: u64 = 64 * 1024;
const WINDOWS: usize = 8;
/// Largest single metadata read (a record, an attribute list, a reparse
/// point are all smaller).
const MAX_READ: u64 = 1 << 20;
/// Most extension records of one file.
pub(crate) const MAX_EXTENSION_RECORDS: usize = 256;

/// Recently read metadata: one [`WINDOW`] of the volume.
struct Window {
    at: u64,
    data: Vec<u8>,
}

/// The volume as the reader reads its metadata: reads stay inside the
/// volume and come from a few cached windows.
pub(crate) struct Volume<'v> {
    inner: &'v mut dyn ReadSeek,
    len: u64,
    geometry: Geometry,
    windows: Vec<Window>,
}

impl<'v> Volume<'v> {
    pub(crate) fn new(inner: &'v mut dyn ReadSeek, len: u64, geometry: Geometry) -> Self {
        Self {
            inner,
            len,
            geometry,
            windows: Vec::new(),
        }
    }

    /// The `size` bytes at `at` of the volume (at most [`MAX_READ`]).
    pub(crate) fn bytes(&mut self, at: u64, size: u64) -> Result<Vec<u8>, DiskError> {
        if size > MAX_READ {
            return Err(invalid(crate::n_!("an NTFS structure is too large")));
        }
        // At most `MAX_READ`: fits in usize.
        let mut data = vec![0; usize::try_from(size).unwrap_or(0)];
        self.fill(at, &mut data).map_err(io_or_invalid)?;
        Ok(data)
    }

    /// The volume itself, for reads of file data (which do not go through
    /// the cache).
    pub(crate) fn inner(&mut self) -> &mut (dyn ReadSeek + 'v) {
        &mut *self.inner
    }

    /// The geometry of the volume.
    pub(crate) fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// The bytes of the volume.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Copies the bytes at `at` of the volume into `out` (inside the volume).
    pub(crate) fn read_into(&mut self, at: u64, out: &mut [u8]) -> Result<(), DiskError> {
        self.fill(at, out).map_err(io_or_invalid)
    }

    /// Copies the bytes at `at` of the stream mapped by `extents` into `out`:
    /// `false` when they are not all mapped.
    pub(crate) fn read_mapped(
        &mut self,
        extents: &[Extent],
        at: u64,
        out: &mut [u8],
    ) -> Result<bool, DiskError> {
        self.fill_mapped(extents, at, out).map_err(io_or_invalid)
    }

    /// Copies the bytes at `at` of the volume into `out`.
    fn fill(&mut self, mut at: u64, mut out: &mut [u8]) -> io::Result<()> {
        if at
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, Outside));
        }
        while !out.is_empty() {
            let start = at - at % WINDOW;
            let index = if let Some(index) = self.windows.iter().position(|w| w.at == start) {
                index
            } else {
                // Inside the volume: at most one window.
                let len = usize::try_from((self.len - start).min(WINDOW)).unwrap_or(0);
                let mut data = vec![0; len];
                self.inner.seek(SeekFrom::Start(start))?;
                self.inner.read_exact(&mut data)?;
                if self.windows.len() >= WINDOWS {
                    self.windows.remove(0);
                }
                self.windows.push(Window { at: start, data });
                self.windows.len() - 1
            };
            let window = &self.windows[index];
            // `at` lies in the window (both fit in usize: a window is small).
            let from = usize::try_from(at - start).unwrap_or(0);
            let count = out.len().min(window.data.len().saturating_sub(from));
            if count == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, Outside));
            }
            out[..count].copy_from_slice(&window.data[from..from + count]);
            out = &mut out[count..];
            at += count as u64;
        }
        Ok(())
    }

    /// Copies the bytes at `at` of the stream mapped by `extents` into `out`:
    /// `false` when they are not mapped (past the extents, or a hole).
    fn fill_mapped(
        &mut self,
        extents: &[Extent],
        mut at: u64,
        mut out: &mut [u8],
    ) -> io::Result<bool> {
        while !out.is_empty() {
            let index = extents.partition_point(|extent| extent.start + extent.len <= at);
            let Some(extent) = extents.get(index).filter(|extent| extent.start <= at) else {
                return Ok(false);
            };
            let Some(real) = extent.at else {
                return Ok(false);
            };
            let into = at - extent.start;
            let count =
                usize::try_from(extent.len - into).map_or(out.len(), |rest| rest.min(out.len()));
            let real = real
                .checked_add(into)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, Outside))?;
            self.fill(real, &mut out[..count])?;
            out = &mut out[count..];
            at += count as u64;
        }
        Ok(true)
    }

    /// The value of `attribute`: `None` when it is longer than `max` bytes.
    /// A non-resident value is read through its data runs (holes read as
    /// zeros); runs that end before the value are refused.
    pub(crate) fn value(
        &mut self,
        attribute: &Attribute<'_>,
        max: u64,
    ) -> Result<Option<Vec<u8>>, DiskError> {
        const INVALID: &str = "an NTFS attribute is invalid";
        let size = attribute.value_length();
        if size > max.min(MAX_READ) {
            return Ok(None);
        }
        if let Some(value) = attribute.resident_value() {
            return value.map(|value| Some(value.to_vec())).map_err(invalid);
        }
        let Geometry { cluster_size, .. } = self.geometry;
        let runs = decode_runs(attribute.runs(), cluster_size, self.len).map_err(invalid)?;
        // At most `MAX_READ`: fits in usize.
        let size = usize::try_from(size).unwrap_or(0);
        let mut data = Vec::with_capacity(size);
        for (clusters, lcn) in runs {
            let left = (size - data.len()) as u64;
            if left == 0 {
                break;
            }
            if clusters == 0 {
                return Err(invalid(INVALID));
            }
            let len = clusters.saturating_mul(cluster_size).min(left);
            match lcn {
                // Inside the volume (`decode_runs`).
                Some(lcn) => data.extend(self.bytes(lcn * cluster_size, len)?),
                // Shorter than `size`: fits in usize.
                None => data.resize(data.len() + usize::try_from(len).unwrap_or(0), 0),
            }
        }
        if data.len() < size {
            return Err(invalid(INVALID));
        }
        Ok(Some(data))
    }
}

/// The error of a read outside the volume.
#[derive(Debug)]
struct Outside;

impl std::fmt::Display for Outside {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(OUTSIDE)
    }
}

impl std::error::Error for Outside {}

const OUTSIDE: &str = "an NTFS structure lies outside the volume";

/// A damaged structure for reads outside the volume, else the I/O error.
fn io_or_invalid(error: io::Error) -> DiskError {
    if error
        .get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Outside>)
    {
        invalid(OUTSIDE)
    } else {
        DiskError::Io(error)
    }
}

/// The master file table, mapped from the data runs in its record 0 and, on
/// fragmented volumes, in its extension records (named by the attribute list
/// of record 0).
#[derive(Debug)]
pub(crate) struct MftMap {
    /// Bytes of the table.
    size: u64,
    /// The table from its start, in order (no holes).
    extents: Vec<Extent>,
}

/// The data runs of the master file table one of its records holds.
struct MftPiece {
    lowest_vcn: u64,
    runs: Vec<(u64, Option<u64>)>,
}

impl MftMap {
    /// Maps the master file table whose record 0 lies at `at`.
    pub(crate) fn read(volume: &mut Volume<'_>, at: u64) -> Result<Self, DiskError> {
        let Geometry {
            cluster_size,
            record_size,
        } = volume.geometry;
        let len = volume.len;
        let raw = volume.bytes(at, record_size)?;
        let record = FileRecord::parse(&raw, cluster_size, len).map_err(invalid)?;
        let mut pieces = Vec::new();
        let mut size = None;
        let mut list = None;
        for attribute in record.attributes() {
            match attribute.kind() {
                DATA if !attribute.named().map_err(invalid)? => {
                    if attribute.is_resident() {
                        return Err(invalid(crate::n_!("the NTFS master file table is invalid")));
                    }
                    let piece = mft_piece(&attribute, cluster_size, len)?;
                    if piece.lowest_vcn == 0 {
                        size = Some(attribute.value_length());
                    }
                    pieces.push(piece);
                }
                ATTRIBUTE_LIST => {
                    list = Some(
                        volume
                            .value(&attribute, MAX_ATTRIBUTE_LIST)?
                            .ok_or(invalid(crate::n_!("an NTFS attribute list is too large")))?,
                    );
                }
                _ => {}
            }
        }
        let size = size.ok_or(invalid(crate::n_!(
            "the NTFS master file table has no data"
        )))?;
        // The extension records that hold more of its data runs.
        let mut pending = Vec::new();
        for entry in list
            .as_deref()
            .map(list_entries)
            .transpose()
            .map_err(invalid)?
            .unwrap_or_default()
        {
            if entry.kind == DATA
                && !entry.named
                && entry.record != 0
                && !pending.contains(&entry.record)
            {
                if pending.len() >= MAX_EXTENSION_RECORDS {
                    return Err(invalid(crate::n_!(
                        "an NTFS file has too many extension records"
                    )));
                }
                pending.push(entry.record);
            }
        }
        // Each round reads the records the runs found so far map, until all
        // are read (or none more can be).
        let mut extents = mft_extents(&mut pieces, cluster_size)?;
        while !pending.is_empty() {
            let mut left = Vec::new();
            for number in pending {
                let Some(offset) = number.checked_mul(record_size) else {
                    return Err(invalid(crate::n_!("the NTFS master file table is invalid")));
                };
                // A record: at most 32 KiB.
                let mut raw = vec![0; usize::try_from(record_size).unwrap_or(0)];
                if !volume
                    .fill_mapped(&extents, offset, &mut raw)
                    .map_err(io_or_invalid)?
                {
                    left.push(number);
                    continue;
                }
                let record = FileRecord::parse(&raw, cluster_size, len).map_err(invalid)?;
                // An extension record of record 0.
                if record.base_record() != 0 {
                    return Err(invalid(crate::n_!("the NTFS master file table is invalid")));
                }
                for attribute in record.attributes() {
                    if attribute.kind() == DATA
                        && !attribute.named().map_err(invalid)?
                        && !attribute.is_resident()
                    {
                        pieces.push(mft_piece(&attribute, cluster_size, len)?);
                    }
                }
            }
            let mapped = mft_extents(&mut pieces, cluster_size)?;
            if !left.is_empty() && mapped.len() == extents.len() {
                return Err(invalid(crate::n_!(
                    "the NTFS master file table cannot be mapped"
                )));
            }
            extents = mapped;
            pending = left;
        }
        let mapped = extents.last().map_or(0, |last| last.start + last.len);
        if mapped < size {
            return Err(invalid(crate::n_!(
                "the NTFS master file table cannot be mapped"
            )));
        }
        Ok(Self { size, extents })
    }

    /// File records of the table.
    pub(crate) fn records(&self, geometry: Geometry) -> u64 {
        self.size / geometry.record_size
    }

    /// The file record `number`, checked and fixed up.
    pub(crate) fn record(
        &self,
        volume: &mut Volume<'_>,
        number: u64,
    ) -> Result<FileRecord, DiskError> {
        let Geometry {
            cluster_size,
            record_size,
        } = volume.geometry;
        if number >= self.records(volume.geometry) {
            return Err(invalid(crate::n_!("an NTFS file record number is invalid")));
        }
        // A record: at most 32 KiB.
        let mut raw = vec![0; usize::try_from(record_size).unwrap_or(0)];
        // Inside the table: `number` is below its records.
        if !volume
            .fill_mapped(&self.extents, number * record_size, &mut raw)
            .map_err(io_or_invalid)?
        {
            return Err(invalid(crate::n_!(
                "the NTFS master file table cannot be mapped"
            )));
        }
        FileRecord::parse(&raw, cluster_size, volume.len).map_err(invalid)
    }
}

/// The data runs of the non-resident `$DATA` attribute `attribute` of the
/// master file table.
fn mft_piece(
    attribute: &Attribute<'_>,
    cluster_size: u64,
    len: u64,
) -> Result<MftPiece, DiskError> {
    Ok(MftPiece {
        lowest_vcn: attribute.lowest_vcn(),
        runs: decode_runs(attribute.runs(), cluster_size, len).map_err(invalid)?,
    })
}

/// The extents of the master file table its `pieces` map without a gap from
/// its start (pieces past a gap wait for the records that fill it); a hole or
/// a piece that overlaps another is refused.
fn mft_extents(pieces: &mut [MftPiece], cluster_size: u64) -> Result<Vec<Extent>, DiskError> {
    const INVALID: DiskError = DiskError::Invalid(Cow::Borrowed(crate::n_!(
        "the NTFS master file table is invalid"
    )));
    pieces.sort_by_key(|piece| piece.lowest_vcn);
    let mut extents = Vec::new();
    let mut next = 0_u64;
    for piece in pieces.iter() {
        if piece.lowest_vcn < next && !piece.runs.is_empty() {
            return Err(INVALID);
        }
        if piece.lowest_vcn != next {
            break;
        }
        for &(clusters, lcn) in &piece.runs {
            let (Some(lcn), true) = (lcn, clusters > 0) else {
                return Err(INVALID);
            };
            if extents.len() >= MAX_EXTENTS {
                return Err(INVALID);
            }
            let start = next.checked_mul(cluster_size).ok_or(INVALID)?;
            let len = clusters.checked_mul(cluster_size).ok_or(INVALID)?;
            start.checked_add(len).ok_or(INVALID)?;
            extents.push(Extent {
                start,
                len,
                at: Some(lcn.checked_mul(cluster_size).ok_or(INVALID)?),
            });
            next = next.checked_add(clusters).ok_or(INVALID)?;
        }
    }
    Ok(extents)
}
