//! The checksums of ext metadata and of the jbd2 journal: CRC-32C chained
//! from a seed without the final inversion (`metadata_csum`, journal
//! checksums v2 and v3), and the CRC-16 of group descriptors (`gdt_csum`).

/// The CRC-32C register `seed` advanced over `data`, as ext4 and jbd2 compute
/// their checksums (`~0` for a fresh one).
pub(super) fn crc32c(seed: u32, data: &[u8]) -> u32 {
    super::super::btrfs::checksum::crc32c_update(seed, data)
}

/// The CRC-16 table (polynomial 0x8005, reflected).
const CRC16_TABLE: [u16; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        #[allow(clippy::cast_possible_truncation)]
        let mut crc = index as u16;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xA001
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
};

/// The CRC-16 register `crc` advanced over `data` (no inversions).
pub(super) fn crc16(crc: u16, data: &[u8]) -> u16 {
    data.iter().fold(crc, |crc, byte| {
        (crc >> 8) ^ CRC16_TABLE[usize::from(crc.to_le_bytes()[0] ^ byte)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_their_references() {
        // CRC-32C of "123456789" is 0xE3069283 with both inversions.
        assert_eq!(!crc32c(!0, b"123456789"), 0xE306_9283);
        // CRC-16/ARC of "123456789".
        assert_eq!(crc16(0, b"123456789"), 0xBB3D);
        // Chaining is the same as one pass.
        assert_eq!(
            crc32c(crc32c(7, b"1234"), b"56789"),
            crc32c(7, b"123456789")
        );
    }
}
