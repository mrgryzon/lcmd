//! Counts the frames in AV1 data by its units ("OBUs"), without decoding it.

const FRAME_HEADER: u8 = 3;
const FRAME: u8 = 6;

/// How many frames `data` holds, or `None` when its units do not fit in it.
pub(super) fn frames(mut data: &[u8]) -> Option<usize> {
    let mut frames = 0;
    while let Some((&header, rest)) = data.split_first() {
        data = rest;
        // The forbidden bit is set in no valid unit.
        if header & 0x80 != 0 {
            return None;
        }
        if header & 0x04 != 0 {
            data = data.get(1..)?;
        }
        let size = if header & 0x02 != 0 {
            leb128(&mut data)?
        } else {
            data.len()
        };
        data = data.get(size..)?;
        if matches!((header >> 3) & 0xF, FRAME_HEADER | FRAME) {
            frames += 1;
        }
    }
    Some(frames)
}

/// A number stored seven bits a byte, the lowest first.
fn leb128(data: &mut &[u8]) -> Option<usize> {
    let mut value = 0_u64;
    for index in 0..8 {
        let (&byte, rest) = data.split_first()?;
        *data = rest;
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return usize::try_from(value).ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::frames;

    #[test]
    fn counts_frames_and_refuses_units_past_the_end() {
        // Temporal delimiter, a frame of two bytes, one without a size.
        assert_eq!(frames(&[0x12, 0, 0x32, 2, 9, 9, 0x30, 1, 2, 3]), Some(2));
        assert_eq!(frames(&[]), Some(0));
        assert_eq!(frames(&[0x32, 5, 1]), None);
        assert_eq!(frames(&[0x32]), None);
        assert_eq!(
            frames(&[0x32, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80]),
            None
        );
        assert_eq!(frames(&[0xB2, 0]), None);
    }
}
