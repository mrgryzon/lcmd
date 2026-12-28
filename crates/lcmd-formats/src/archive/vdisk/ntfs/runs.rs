//! Data runs (mapping pairs): where the clusters of a non-resident attribute
//! lie.
use super::super::{DiskError, invalid};

/// Most data runs of one file.
pub(crate) const MAX_EXTENTS: usize = 1 << 20;

/// One data run of a stream: `len` bytes of it from `start`, at `at` of the
/// volume (`None`: a hole, read as zeros).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Extent {
    pub start: u64,
    pub len: u64,
    pub at: Option<u64>,
}

/// The data runs `runs` (mapping pairs): clusters and the first cluster
/// (`None`: a hole), checked to lie inside a volume of `len` bytes with
/// clusters of `cluster_size`. The list ends at a zero byte or at the end of
/// `runs`; each run takes at least one byte, so there are at most
/// `runs.len()` of them.
pub(crate) fn decode_runs(
    runs: &[u8],
    cluster_size: u64,
    len: u64,
) -> Result<Vec<(u64, Option<u64>)>, &'static str> {
    const OUTSIDE: &str = "an NTFS data run lies outside the volume";
    let mut decoded = Vec::new();
    let mut at = 0;
    let mut lcn = 0_u64;
    while let Some(&header) = runs.get(at) {
        if header == 0 {
            break;
        }
        let count_bytes = usize::from(header & 0x0F);
        let offset_bytes = usize::from(header >> 4);
        if count_bytes > 8 || offset_bytes > 8 {
            return Err("an NTFS data run is invalid");
        }
        let Some(fields) = runs.get(at + 1..at + 1 + count_bytes + offset_bytes) else {
            return Err("an NTFS data run is invalid");
        };
        let mut count = [0; 8];
        count[..count_bytes].copy_from_slice(&fields[..count_bytes]);
        let count = u64::from_le_bytes(count);
        let mut delta = [0; 8];
        delta[..offset_bytes].copy_from_slice(&fields[count_bytes..]);
        // Sign-extends the `offset_bytes` bytes (none: a hole).
        let unused = 64 - 8 * u32::try_from(offset_bytes).unwrap_or(8);
        let delta = i64::from_le_bytes(delta)
            .wrapping_shl(unused)
            .wrapping_shr(unused);
        if delta != 0 {
            lcn = lcn
                .checked_add_signed(delta)
                .ok_or("an NTFS data run is invalid")?;
            let end = count
                .checked_add(lcn)
                .and_then(|clusters| clusters.checked_mul(cluster_size))
                .ok_or(OUTSIDE)?;
            if end > len {
                return Err(OUTSIDE);
            }
        }
        decoded.push((count, (delta != 0).then_some(lcn)));
        at += 1 + count_bytes + offset_bytes;
    }
    Ok(decoded)
}

/// Appends the decoded data runs `runs` of a stream to its extents `extents`
/// (which end where these runs start), in bytes of a volume of `len` bytes
/// with clusters of `cluster_size`: empty runs, runs past the volume and more
/// than [`MAX_EXTENTS`] extents are refused.
pub(crate) fn append_extents(
    extents: &mut Vec<Extent>,
    runs: &[(u64, Option<u64>)],
    cluster_size: u64,
    len: u64,
) -> Result<(), DiskError> {
    const INVALID: &str = "an NTFS file has invalid data";
    let mut start = extents.last().map_or(0, |last| last.start + last.len);
    for &(clusters, lcn) in runs {
        if clusters == 0 {
            return Err(invalid(INVALID));
        }
        let bytes = clusters.checked_mul(cluster_size).ok_or(invalid(INVALID))?;
        let at = lcn
            .map(|lcn| lcn.checked_mul(cluster_size).ok_or(invalid(INVALID)))
            .transpose()?;
        if at.is_some_and(|at| at.checked_add(bytes).is_none_or(|end| end > len)) {
            return Err(invalid(crate::n_!(
                "an NTFS data run lies outside the volume"
            )));
        }
        if extents.len() >= MAX_EXTENTS {
            return Err(invalid(crate::n_!("an NTFS file has too many data runs")));
        }
        extents.push(Extent {
            start,
            len: bytes,
            at,
        });
        start = start.checked_add(bytes).ok_or(invalid(INVALID))?;
    }
    Ok(())
}

/// `extents` with what lies past `initialized` read as zeros.
pub(crate) fn zero_past(extents: Vec<Extent>, initialized: u64) -> Vec<Extent> {
    let mut out = Vec::with_capacity(extents.len() + 1);
    for extent in extents {
        let end = extent.start + extent.len;
        if extent.at.is_none() || end <= initialized {
            out.push(extent);
        } else if extent.start >= initialized {
            out.push(Extent { at: None, ..extent });
        } else {
            let kept = initialized - extent.start;
            out.push(Extent {
                len: kept,
                ..extent
            });
            out.push(Extent {
                start: initialized,
                len: extent.len - kept,
                at: None,
            });
        }
    }
    out
}
