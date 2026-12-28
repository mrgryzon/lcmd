//! A minimal H.264 sequence parameter set parser (ITU-T H.264 7.3.2.1.1)
//! for the picture size after cropping, bit depth, sample aspect ratio and
//! the frame rate from the VUI timing information, and the MPEG-1/2 video
//! sequence header (size, aspect, frame rate code).
//!
//! The input is a bounded slice; exp-Golomb codes longer than 32 bits, loop
//! counts out of the standard's range and reads past the end fail with
//! `None`, and all size arithmetic is checked.

/// Bytes of an SPS NAL unit that are parsed (real ones are well below).
pub(super) const MAX_SPS_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct VideoParams {
    pub width: u64,
    pub height: u64,
    /// Display width and height (any unit: only the ratio is used).
    pub display: Option<(u64, u64)>,
    pub frame_rate: Option<f64>,
    pub bit_depth: u32,
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(u32::from(bit))
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0_u32;
        for _ in 0..count.min(32) {
            value = (value << 1) | self.bit()?;
        }
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        self.bit().map(|bit| bit == 1)
    }

    /// Unsigned exp-Golomb, at most 32 bits.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.bits(zeros)?;
        // zeros <= 31, so the sum fits in u64 and is at most 2^32 - 2.
        u32::try_from((1_u64 << zeros) - 1 + u64::from(rest)).ok()
    }

    /// Signed exp-Golomb.
    fn se(&mut self) -> Option<i64> {
        let code = i64::from(self.ue()?);
        Some(if code % 2 == 1 {
            (code + 1) / 2
        } else {
            -(code / 2)
        })
    }
}

/// Removes the emulation prevention bytes (`00 00 03` → `00 00`).
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len().min(MAX_SPS_BYTES));
    let mut zeros = 0;
    for &byte in nal.iter().take(MAX_SPS_BYTES) {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

const SAR: [(u64, u64); 16] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

/// Parses an SPS: `nal` starts after the NAL header byte.
pub(super) fn parse_sps(nal: &[u8]) -> Option<VideoParams> {
    let data = unescape(nal);
    let mut bits = Bits {
        data: &data,
        pos: 0,
    };
    let profile = bits.bits(8)?;
    bits.bits(16)?; // constraint flags, level
    bits.ue()?; // seq_parameter_set_id
    let mut chroma_format = 1;
    let mut separate_planes = false;
    let mut bit_depth = 8;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format = bits.ue()?;
        if chroma_format > 3 {
            return None;
        }
        if chroma_format == 3 {
            separate_planes = bits.flag()?;
        }
        bit_depth = bits.ue()?.checked_add(8).filter(|depth| *depth <= 14)?;
        bits.ue()?; // bit_depth_chroma_minus8
        bits.flag()?; // qpprime_y_zero_transform_bypass_flag
        if bits.flag()? {
            let lists = if chroma_format == 3 { 12 } else { 8 };
            for index in 0..lists {
                if bits.flag()? {
                    skip_scaling_list(&mut bits, if index < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    bits.ue()?; // log2_max_frame_num_minus4
    match bits.ue()? {
        0 => {
            bits.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            bits.flag()?;
            bits.se()?;
            bits.se()?;
            let cycle = bits.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                bits.se()?;
            }
        }
        2 => {}
        _ => return None,
    }
    bits.ue()?; // max_num_ref_frames
    bits.flag()?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = u64::from(bits.ue()?) + 1;
    let height_units = u64::from(bits.ue()?) + 1;
    let frame_mbs_only = bits.flag()?;
    if !frame_mbs_only {
        bits.flag()?; // mb_adaptive_frame_field_flag
    }
    bits.flag()?; // direct_8x8_inference_flag
    let field_factor = if frame_mbs_only { 1 } else { 2 };
    let mut width = width_mbs.checked_mul(16)?;
    let mut height = height_units.checked_mul(16 * field_factor)?;
    if bits.flag()? {
        let (left, right, top, bottom) = (bits.ue()?, bits.ue()?, bits.ue()?, bits.ue()?);
        let chroma_array = if separate_planes { 0 } else { chroma_format };
        let (unit_x, unit_y) = match chroma_array {
            0 | 3 => (1, field_factor),
            1 => (2, 2 * field_factor),
            _ => (2, field_factor),
        };
        width = width.checked_sub(unit_x * (u64::from(left) + u64::from(right)))?;
        height = height.checked_sub(unit_y * (u64::from(top) + u64::from(bottom)))?;
    }
    let mut params = VideoParams {
        width,
        height,
        bit_depth,
        ..VideoParams::default()
    };
    // The VUI is optional; a malformed one keeps the size.
    if bits.flag() == Some(true) {
        let _ = parse_vui(&mut bits, &mut params);
    }
    Some(params)
}

fn skip_scaling_list(bits: &mut Bits<'_>, size: usize) -> Option<()> {
    let (mut last, mut next) = (8_i64, 8_i64);
    for _ in 0..size {
        if next != 0 {
            let delta = bits.se()?;
            next = (last + delta).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

fn parse_vui(bits: &mut Bits<'_>, params: &mut VideoParams) -> Option<()> {
    if bits.flag()? {
        let idc = bits.bits(8)?;
        let sar = if idc == 255 {
            Some((u64::from(bits.bits(16)?), u64::from(bits.bits(16)?)))
        } else {
            usize::try_from(idc)
                .ok()
                .and_then(|idc| idc.checked_sub(1))
                .and_then(|index| SAR.get(index).copied())
        };
        if let Some((sar_w, sar_h)) = sar.filter(|(w, h)| *w > 0 && *h > 0) {
            params.display = Some((
                params.width.checked_mul(sar_w)?,
                params.height.checked_mul(sar_h)?,
            ));
        }
    }
    if bits.flag()? {
        bits.flag()?; // overscan_appropriate_flag
    }
    if bits.flag()? {
        bits.bits(4)?; // video_format, video_full_range_flag
        if bits.flag()? {
            bits.bits(24)?; // colour primaries, transfer, matrix
        }
    }
    if bits.flag()? {
        bits.ue()?;
        bits.ue()?;
    }
    if bits.flag()? {
        let units = bits.bits(32)?;
        let scale = bits.bits(32)?;
        if units > 0 && scale > 0 {
            params.frame_rate = Some(f64::from(scale) / (2.0 * f64::from(units)));
        }
    }
    Some(())
}

/// Parses an MPEG-1/2 video sequence header: `data` starts after the
/// `00 00 01 B3` start code. `mpeg2` selects the aspect ratio meaning.
pub(super) fn parse_sequence_header(data: &[u8], mpeg2: bool) -> Option<VideoParams> {
    let (a, b, c, d) = (
        u64::from(*data.first()?),
        u64::from(*data.get(1)?),
        u64::from(*data.get(2)?),
        *data.get(3)?,
    );
    let width = (a << 4) | (b >> 4);
    let height = ((b & 0x0F) << 8) | c;
    if width == 0 || height == 0 {
        return None;
    }
    let display = match (mpeg2, d >> 4) {
        (true, 2) => Some((4, 3)),
        (true, 3) => Some((16, 9)),
        (true, 4) => Some((221, 100)),
        _ => None,
    };
    let frame_rate = match d & 0x0F {
        1 => Some(24_000.0 / 1001.0),
        2 => Some(24.0),
        3 => Some(25.0),
        4 => Some(30_000.0 / 1001.0),
        5 => Some(30.0),
        6 => Some(50.0),
        7 => Some(60_000.0 / 1001.0),
        8 => Some(60.0),
        _ => None,
    };
    Some(VideoParams {
        width,
        height,
        display,
        frame_rate,
        bit_depth: 8,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Writes bits and exp-Golomb codes, for SPS fixtures.
    #[derive(Default)]
    pub struct BitWriter {
        bytes: Vec<u8>,
        used: u32,
    }

    impl BitWriter {
        pub fn bits(&mut self, value: u64, count: u32) -> &mut Self {
            for index in (0..count).rev() {
                if self.used.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let bit = u8::try_from((value >> index) & 1).unwrap();
                *self.bytes.last_mut().unwrap() |= bit << (7 - self.used % 8);
                self.used += 1;
            }
            self
        }

        pub fn ue(&mut self, value: u64) -> &mut Self {
            let code = value + 1;
            let len = 64 - code.leading_zeros();
            self.bits(0, len - 1).bits(code, len)
        }

        pub fn finish(&mut self) -> Vec<u8> {
            // rbsp_stop_one_bit and alignment.
            self.bits(1, 1);
            std::mem::take(&mut self.bytes)
        }
    }

    /// Inserts emulation prevention bytes, as an encoder does.
    pub fn escape(rbsp: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut zeros = 0;
        for &byte in rbsp {
            if zeros >= 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            out.push(byte);
        }
        out
    }

    /// A High profile 1920 × 1080 SPS (1088 coded, cropped by 8 lines) with a
    /// 1:1 SAR and 25 fps timing.
    pub fn sps_1080p() -> Vec<u8> {
        let mut w = BitWriter::default();
        w.bits(100, 8).bits(0, 8).bits(40, 8).ue(0);
        w.ue(1).ue(0).ue(0).bits(0, 1).bits(0, 1); // 4:2:0, 8 bit, no scaling
        w.ue(0).ue(0).ue(0); // frame_num, poc type 0, poc lsb
        w.ue(4).bits(0, 1); // ref frames, gaps
        w.ue(119).ue(67); // 120 × 68 macroblocks
        w.bits(1, 1).bits(1, 1); // frame_mbs_only, direct_8x8
        w.bits(1, 1).ue(0).ue(0).ue(0).ue(4); // crop bottom 4 × 2 lines
        w.bits(1, 1); // vui
        w.bits(1, 1).bits(1, 8); // SAR 1:1
        w.bits(0, 1).bits(0, 1).bits(0, 1); // overscan, signal type, chroma loc
        w.bits(1, 1).bits(1, 32).bits(50, 32).bits(1, 1); // 25 fps
        w.finish()
    }

    #[test]
    fn sps_gives_cropped_size_and_frame_rate() {
        let params = parse_sps(&escape(&sps_1080p())).unwrap();
        assert_eq!((params.width, params.height), (1920, 1080));
        assert_eq!(params.frame_rate, Some(25.0));
        assert_eq!(params.bit_depth, 8);
        assert_eq!(params.display, Some((1920, 1080)));
    }

    #[test]
    fn sps_with_anamorphic_sar_and_escapes() {
        let mut w = BitWriter::default();
        w.bits(77, 8).bits(0, 8).bits(30, 8).ue(0); // Main profile
        w.ue(0).ue(2); // poc type 2
        w.ue(1).bits(0, 1);
        w.ue(44).ue(35); // 720 × 576
        w.bits(1, 1).bits(1, 1).bits(0, 1);
        w.bits(1, 1).bits(1, 1).bits(2, 8); // vui, SAR 12:11
        let sps = w.finish();
        let params = parse_sps(&escape(&sps)).unwrap();
        assert_eq!((params.width, params.height), (720, 576));
        assert_eq!(params.display, Some((720 * 12, 576 * 11)));
        // An emulation prevention byte is removed.
        assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3]), vec![0, 0, 1, 0, 0]);
    }

    #[test]
    fn hostile_sps_fails_cleanly() {
        assert_eq!(parse_sps(&[]), None);
        assert_eq!(parse_sps(&[100, 0, 40, 0, 0, 0, 0, 0]), None);
        // Cropping more than the picture.
        let mut w = BitWriter::default();
        w.bits(66, 8)
            .bits(0, 16)
            .ue(0)
            .ue(0)
            .ue(0)
            .ue(0)
            .ue(1)
            .bits(0, 1);
        w.ue(0).ue(0).bits(1, 1).bits(1, 1);
        w.bits(1, 1).ue(100).ue(0).ue(0).ue(0);
        assert_eq!(parse_sps(&w.finish()), None);
        for len in 0..sps_1080p().len() {
            let _ = parse_sps(&sps_1080p()[..len]);
        }
    }

    #[test]
    fn mpeg2_sequence_header() {
        let params = parse_sequence_header(&[0x2D, 0x02, 0x40, 0x33], true).unwrap();
        assert_eq!((params.width, params.height), (720, 576));
        assert_eq!(params.display, Some((16, 9)));
        assert_eq!(params.frame_rate, Some(25.0));
        assert_eq!(parse_sequence_header(&[0, 0, 0, 0], true), None);
    }
}
