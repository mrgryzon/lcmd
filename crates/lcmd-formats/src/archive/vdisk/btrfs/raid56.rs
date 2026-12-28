//! Reading the pieces of a chunk map ([`Mapping`]): a copy, or for RAID5 and
//! RAID6 the piece rebuilt from the rest of its row.
//!
//! A piece of a RAID5 or RAID6 chunk has one copy, its data unit. When that
//! cannot be read (its device is missing, a read fails) or does not match its
//! checksums, the reader rebuilds it ([`read_piece`] with the attempts after
//! the copies): first from P and the other data units of the row (with Q too
//! when one more data unit is lost, RAID6), then, for RAID6, from Q and the
//! other data units without P (for a damaged P). Units on missing devices
//! and units that cannot be read count as lost; the shared parity math is in
//! `vdisk/parity.rs`. A row with more units lost than its profile tolerates
//! fails with the missing devices named ([`MissingDevice`]), or as damaged
//! when none is missing.
//!
//! Memory: a rebuild reads the row at the offset of the piece, at most
//! [`MAX_STRIPES`] blocks of at most [`MAX_PARITY_PIECE`] bytes (the chunk
//! map caps both).
//!
//! [`MissingDevice`]: super::devices::MissingDevice
//! [`MAX_STRIPES`]: super::chunks::MAX_STRIPES
use std::io::{self, Read, Seek};

use super::super::parity::{Block, rebuild};
use super::chunks::{MAX_PARITY_PIECE, Mapping, Parity};
use super::devices::{DeviceReader, missing_devices, missing_devids};

fn not_rebuilt() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::i18n::gettext("a Btrfs RAID stripe cannot be read or rebuilt from its parity"),
    )
}

/// Reads attempt `attempt` (below [`Mapping::attempts`]) of the piece
/// `mapping` into `buffer` (at most the piece's length): copy `attempt`, or
/// the piece rebuilt from its row (from P, then from Q alone).
pub fn read_piece<R: Read + Seek>(
    devices: &mut DeviceReader<R>,
    mapping: &Mapping,
    attempt: usize,
    buffer: &mut [u8],
) -> io::Result<()> {
    if let Some(&(devid, offset)) = mapping.copies.get(attempt) {
        return devices.read(devid, offset, buffer);
    }
    let Some(parity) = &mapping.parity else {
        return Err(not_rebuilt());
    };
    match attempt - mapping.copies.len() {
        0 => rebuild_piece(devices, parity, true, buffer),
        1 if parity.q.is_some() => rebuild_piece(devices, parity, false, buffer),
        _ => Err(not_rebuilt()),
    }
}

/// Rebuilds data unit `parity.target` of its row into `buffer`, with P when
/// `with_p`, and Q when the row has one.
fn rebuild_piece<R: Read + Seek>(
    devices: &mut DeviceReader<R>,
    parity: &Parity,
    with_p: bool,
    buffer: &mut [u8],
) -> io::Result<()> {
    let len = buffer.len();
    if len as u64 > MAX_PARITY_PIECE || parity.target >= parity.data.len() {
        return Err(not_rebuilt());
    }
    let mut absent = Vec::new();
    let mut read = |place: (u64, u64)| -> Option<Vec<u8>> {
        let mut bytes = vec![0; len];
        match devices.read(place.0, place.1, &mut bytes) {
            Ok(()) => Some(bytes),
            Err(error) => {
                if let Some(devids) = missing_devids(&error) {
                    absent.extend_from_slice(devids);
                }
                None
            }
        }
    };
    let data: Vec<Option<Vec<u8>>> = parity
        .data
        .iter()
        .enumerate()
        .map(|(index, &place)| {
            if index == parity.target {
                None
            } else {
                read(place)
            }
        })
        .collect();
    let p = if with_p { read(parity.p) } else { None };
    let q = parity.q.and_then(&mut read);
    let blocks: Vec<Block<'_>> = data
        .iter()
        .enumerate()
        .map(|(weight, bytes)| Block {
            weight,
            bytes: bytes.as_deref(),
        })
        .collect();
    if rebuild(&blocks, p.as_deref(), q.as_deref(), parity.target, buffer) {
        return Ok(());
    }
    if absent.is_empty() {
        Err(not_rebuilt())
    } else {
        Err(missing_devices(absent))
    }
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)]
mod tests {
    use super::super::super::parity::{gf_pow, mul_xor_into, xor_into};
    use super::*;
    use std::io::Cursor;

    /// Bytes of a unit, and of each device: devices 1 to 4 lie side by side
    /// in one disk, device `devid` from `(devid - 1) * SPAN`.
    const UNIT: usize = 8;
    const SPAN: u64 = 64;

    /// A disk of four devices with one RAID6 row at offset 16 of each, its
    /// data units, and its parity places.
    fn row() -> (Vec<u8>, Vec<Vec<u8>>, Parity) {
        // Data units 0 and 1 on devices 2 and 3, P on 4, Q on 1.
        let data = vec![vec![0x11_u8; UNIT], (0..UNIT as u8).collect::<Vec<u8>>()];
        let mut p = vec![0; UNIT];
        let mut q = vec![0; UNIT];
        for (weight, bytes) in data.iter().enumerate() {
            xor_into(&mut p, bytes);
            mul_xor_into(&mut q, bytes, gf_pow(weight));
        }
        let mut disk = vec![0_u8; 4 * SPAN as usize];
        let mut put = |devid: u64, bytes: &[u8]| {
            let at = ((devid - 1) * SPAN + 16) as usize;
            disk[at..at + UNIT].copy_from_slice(bytes);
        };
        put(2, &data[0]);
        put(3, &data[1]);
        put(4, &p);
        put(1, &q);
        let parity = Parity {
            data: vec![(2, 16), (3, 16)],
            target: 1,
            p: (4, 16),
            q: Some((1, 16)),
        };
        (disk, data, parity)
    }

    /// A device reader over `disk` where only the devices `present` are
    /// found (device `devid` is the region `(devid - 1) * SPAN`).
    fn reader(disk: Vec<u8>, present: &[u64]) -> DeviceReader<Cursor<Vec<u8>>> {
        let layout = super::super::devices::test_layout(
            present
                .iter()
                .map(|&devid| (devid, (devid - 1) * SPAN, SPAN))
                .collect(),
        );
        DeviceReader::new(Cursor::new(disk), layout)
    }

    fn mapping(parity: Parity) -> Mapping {
        Mapping {
            len: UNIT as u64,
            copies: vec![parity.data[parity.target]],
            parity: Some(parity),
        }
    }

    #[test]
    fn pieces_are_rebuilt_from_p_or_q() {
        let (disk, data, parity) = row();
        let mapping = mapping(parity);
        assert_eq!(mapping.attempts(), 3);
        let mut out = [0; UNIT];
        // Every device: the copy; the rebuilds give the same bytes.
        let mut all = reader(disk.clone(), &[1, 2, 3, 4]);
        for attempt in 0..3 {
            out.fill(0);
            read_piece(&mut all, &mapping, attempt, &mut out).unwrap();
            assert_eq!(out, *data[1], "{attempt}");
        }
        assert!(read_piece(&mut all, &mapping, 3, &mut out).is_err());
        // Without the target's device 3: from P; without P too: from Q.
        let mut without = reader(disk.clone(), &[1, 2, 4]);
        let error = read_piece(&mut without, &mapping, 0, &mut out).unwrap_err();
        assert_eq!(missing_devids(&error), Some(&[3][..]));
        read_piece(&mut without, &mapping, 1, &mut out).unwrap();
        assert_eq!(out, *data[1]);
        let mut two = reader(disk.clone(), &[1, 2]);
        out.fill(0);
        read_piece(&mut two, &mapping, 2, &mut out).unwrap();
        assert_eq!(out, *data[1]);
        // The rebuild with P uses Q for what P lacks.
        out.fill(0);
        read_piece(&mut two, &mapping, 1, &mut out).unwrap();
        assert_eq!(out, *data[1]);
        // Neither P nor Q: the missing devices are named.
        let mut alone = reader(disk.clone(), &[2]);
        let error = read_piece(&mut alone, &mapping, 1, &mut out).unwrap_err();
        assert_eq!(missing_devids(&error), Some(&[1, 4][..]));
        // Both data units lost: P and Q.
        let mut pq = reader(disk.clone(), &[1, 4]);
        read_piece(&mut pq, &mapping, 1, &mut out).unwrap();
        assert_eq!(out, *data[1]);
        // Three lost: the missing devices are named.
        let mut one = reader(disk, &[1]);
        let error = read_piece(&mut one, &mapping, 1, &mut out).unwrap_err();
        assert_eq!(missing_devids(&error), Some(&[2, 4][..]));
        // A piece longer than a rebuild reads at most.
        let mut long = vec![0; MAX_PARITY_PIECE as usize + 1];
        assert!(read_piece(&mut pq, &mapping, 1, &mut long).is_err());
    }
}
