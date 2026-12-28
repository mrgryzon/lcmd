//! The NTFS boot sector: the geometry of the volume.
use super::super::{DiskError, invalid, le16, le64};

/// The bytes of the boot sector.
pub(crate) const BOOT_SECTOR_LEN: usize = 512;
/// Largest file record accepted (Windows writes 1 KiB, or 4 KiB on 4Kn disks).
pub(crate) const MAX_RECORD_SIZE: u64 = 32 * 1024;

/// The geometry of an NTFS volume, from its boot sector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Geometry {
    pub cluster_size: u64,
    pub record_size: u64,
}

/// The geometry of the NTFS volume whose boot sector is `boot` and that is
/// `len` bytes long, if the boot sector fits it: sector, cluster and record
/// sizes in their ranges, the volume and the first record of the master file
/// table inside `len`.
pub(crate) fn check_boot_sector(boot: &[u8], len: u64) -> Result<Geometry, DiskError> {
    if boot.len() < BOOT_SECTOR_LEN || boot.get(3..11) != Some(b"NTFS    ") {
        return Err(invalid(crate::n_!("the NTFS boot sector is missing")));
    }
    if boot[510..512] != [0x55, 0xAA] {
        return Err(invalid(crate::n_!("the NTFS boot sector has no signature")));
    }
    let sector_size = u64::from(le16(boot, 0x0B));
    if !(512..=4096).contains(&sector_size) || !sector_size.is_power_of_two() {
        return Err(invalid(crate::n_!("the NTFS sector size is invalid")));
    }
    let per_cluster = boot[0x0D];
    let sectors_per_cluster = if per_cluster > 128 {
        // A negative exponent: 2^-n sectors.
        let exponent = 256 - u32::from(per_cluster);
        if exponent > 12 {
            return Err(invalid(crate::n_!("the NTFS cluster size is invalid")));
        }
        1_u64 << exponent
    } else if per_cluster.is_power_of_two() {
        u64::from(per_cluster)
    } else {
        return Err(invalid(crate::n_!("the NTFS cluster size is invalid")));
    };
    let cluster_size = sectors_per_cluster * sector_size;
    if !(512..=2 << 20).contains(&cluster_size) {
        return Err(invalid(crate::n_!("the NTFS cluster size is invalid")));
    }
    let size = le64(boot, 0x28)
        .checked_mul(sector_size)
        .ok_or(invalid(crate::n_!("the NTFS volume size is invalid")))?;
    if size == 0 || size > len {
        return Err(invalid(crate::n_!(
            "the NTFS file system is larger than its volume"
        )));
    }
    // A cluster count (positive) or a power of two (negative).
    let record_info = boot[0x40].cast_signed();
    let record_size = if record_info > 0 {
        cluster_size * u64::from(record_info.unsigned_abs())
    } else {
        let exponent = u32::from(record_info.unsigned_abs());
        if !(10..=12).contains(&exponent) {
            return Err(invalid(crate::n_!("the NTFS file record size is invalid")));
        }
        1 << exponent
    };
    if !(1024..=MAX_RECORD_SIZE).contains(&record_size) {
        return Err(invalid(crate::n_!("the NTFS file record size is invalid")));
    }
    if mft_offset(boot, cluster_size)
        .and_then(|at| at.checked_add(record_size))
        .is_none_or(|end| end > size)
    {
        return Err(invalid(crate::n_!(
            "the NTFS master file table lies outside the volume"
        )));
    }
    Ok(Geometry {
        cluster_size,
        record_size,
    })
}

/// Where the master file table starts, by the boot sector `boot` of a volume
/// with clusters of `cluster_size` (`None`: cluster 0 or past `u64`).
pub(crate) fn mft_offset(boot: &[u8], cluster_size: u64) -> Option<u64> {
    let cluster = le64(boot, 0x30);
    if cluster == 0 {
        return None;
    }
    cluster.checked_mul(cluster_size)
}
