//! Small photo and music files built in memory, for the Multi-rename tests of
//! `lcmd-core` and `lcmd-app` (which includes this file by path).
#![allow(dead_code)]

fn u32_of(value: usize) -> u32 {
    u32::try_from(value).expect("a small fixture")
}

/// One ASCII entry of a TIFF directory; the text goes after the directories.
fn ascii_entry(directory: &mut Vec<u8>, data: &mut Vec<u8>, data_at: usize, tag: u16, text: &str) {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    directory.extend_from_slice(&tag.to_le_bytes());
    directory.extend_from_slice(&2_u16.to_le_bytes());
    directory.extend_from_slice(&u32_of(bytes.len()).to_le_bytes());
    if bytes.len() <= 4 {
        bytes.resize(4, 0);
        directory.extend_from_slice(&bytes);
    } else {
        directory.extend_from_slice(&u32_of(data_at + data.len()).to_le_bytes());
        data.extend_from_slice(&bytes);
    }
}

/// A JPEG of 3 × 2 pixels with EXIF: the camera maker and model and, when
/// given, the date taken (`"2024:05:06 07:08:09"`).
pub fn jpeg(taken: Option<&str>, make: &str, model: &str) -> Vec<u8> {
    let exif_count = usize::from(taken.is_some());
    // Header, directory of 3 entries, the Exif directory, then the texts.
    let exif_at = 8 + 2 + 3 * 12 + 4;
    let data_at = exif_at + 2 + exif_count * 12 + 4;
    let mut data = Vec::new();
    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&8_u32.to_le_bytes());
    tiff.extend_from_slice(&3_u16.to_le_bytes());
    ascii_entry(&mut tiff, &mut data, data_at, 0x010F, make);
    ascii_entry(&mut tiff, &mut data, data_at, 0x0110, model);
    tiff.extend_from_slice(&0x8769_u16.to_le_bytes());
    tiff.extend_from_slice(&4_u16.to_le_bytes());
    tiff.extend_from_slice(&1_u32.to_le_bytes());
    tiff.extend_from_slice(&u32_of(exif_at).to_le_bytes());
    tiff.extend_from_slice(&0_u32.to_le_bytes());
    tiff.extend_from_slice(&u16::from(taken.is_some()).to_le_bytes());
    if let Some(taken) = taken {
        ascii_entry(&mut tiff, &mut data, data_at, 0x9003, taken);
    }
    tiff.extend_from_slice(&0_u32.to_le_bytes());
    tiff.extend(data);

    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(
        &u16::try_from(tiff.len() + 8)
            .expect("a small fixture")
            .to_be_bytes(),
    );
    out.extend_from_slice(b"Exif\0\0");
    out.extend(tiff);
    // SOF2 (progressive), 8 bits, 2 × 3, three components.
    out.extend_from_slice(&[0xFF, 0xC2, 0, 17, 8, 0, 2, 0, 3, 3]);
    out.extend_from_slice(&[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

/// A FLAC file of two seconds with these Vorbis comments (`"TITLE=…"`).
pub fn flac(comments: &[&str]) -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(&[0, 0, 0, 34]);
    out.extend_from_slice(&4096_u16.to_be_bytes());
    out.extend_from_slice(&4096_u16.to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    let packed: u64 = (44_100 << 44) | (1 << 41) | (15 << 36) | 0x0001_5888;
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0; 16]);
    let mut block = Vec::new();
    block.extend_from_slice(&4_u32.to_le_bytes());
    block.extend_from_slice(b"lcmd");
    block.extend_from_slice(&u32_of(comments.len()).to_le_bytes());
    for comment in comments {
        block.extend_from_slice(&u32_of(comment.len()).to_le_bytes());
        block.extend_from_slice(comment.as_bytes());
    }
    // The last metadata block: Vorbis comments, with a 24-bit length.
    let length = u32_of(block.len()).to_be_bytes();
    assert_eq!(length[0], 0, "a block of at most 16 MiB");
    out.extend_from_slice(&[0x84, length[1], length[2], length[3]]);
    out.extend(block);
    // One frame header so the stream is not empty.
    out.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x18, 0, 0]);
    out.extend(vec![0; 64]);
    out
}
