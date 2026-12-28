//! Raw CD sectors for tests: 2048-byte sectors of an ISO image as raw Mode 1 or
//! Mode 2 (XA Form 1) sectors, and CD audio (a sine wave).
//!
//! Only std is used: the file is included by the core unit tests, the core
//! integration tests and the app's GUI tests.
#![allow(dead_code, clippy::pedantic)]

pub const RAW: usize = 2352;
pub const USER: usize = 2048;

fn bcd(n: usize) -> u8 {
    (((n / 10) << 4) | (n % 10)) as u8
}

/// The 2048-byte sectors of `iso` as raw sectors of `mode` (1, or 2 for XA
/// Form 1): sync, header (address from 00:02:00), subheader, data, zero EDC/ECC.
pub fn raw_sectors(iso: &[u8], mode: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(iso.len() / USER * RAW);
    for (lba, sector) in iso.chunks(USER).enumerate() {
        let address = lba + 150;
        out.push(0);
        out.extend_from_slice(&[0xFF; 10]);
        out.push(0);
        out.extend_from_slice(&[
            bcd(address / 4500),
            bcd(address / 75 % 60),
            bcd(address % 75),
            mode,
        ]);
        if mode == 2 {
            out.extend_from_slice(&[0, 0, 8, 0, 0, 0, 8, 0]);
        }
        out.extend_from_slice(sector);
        out.resize(out.len() + USER - sector.len(), 0);
        out.resize((lba + 1) * RAW, 0);
    }
    out
}

/// `sectors` audio sectors: 16-bit stereo samples, little-endian (or
/// big-endian), a sine wave in the left channel and half of it in the right,
/// starting at sample `phase`.
pub fn sine(sectors: usize, phase: usize, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(sectors * RAW);
    for i in 0..sectors * 588 {
        let x = (i + phase) as f64 * 2.0 * std::f64::consts::PI * 441.0 / 44100.0;
        let left = (12000.0 * x.sin()) as i16;
        let right = left / 2;
        for sample in [left, right] {
            if big_endian {
                out.extend_from_slice(&sample.to_be_bytes());
            } else {
                out.extend_from_slice(&sample.to_le_bytes());
            }
        }
    }
    out
}
