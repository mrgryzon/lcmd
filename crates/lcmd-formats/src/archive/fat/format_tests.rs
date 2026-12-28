use std::io::{Cursor, Read};
use std::time::UNIX_EPOCH;

use proptest::prelude::*;

use super::*;
use crate::archive::fat::{FatEntry, FatVolume, FatWriter, FileOptions, Limits, Region};
use crate::vfs::CancelToken;

fn scan(image: &[u8]) -> (Option<String>, Vec<FatEntry>) {
    let volume = FatVolume::open(
        &mut Cursor::new(image),
        Region::whole(image.len() as u64),
        true,
    )
    .unwrap();
    let mut entries = Vec::new();
    let info = volume
        .scan(
            &mut Cursor::new(image),
            Limits::default(),
            &CancelToken::default(),
            &mut |entry| {
                entries.push(entry);
                Ok::<(), crate::archive::fat::FatError>(())
            },
        )
        .unwrap();
    (info.label, entries)
}

fn writer(image: Vec<u8>) -> FatWriter<Cursor<Vec<u8>>> {
    let region = Region::whole(image.len() as u64);
    FatWriter::open(
        Cursor::new(image),
        region,
        true,
        Limits::default(),
        &CancelToken::default(),
    )
    .unwrap()
}

/// Sectors, sectors per cluster, root entries, media byte, sectors per FAT and
/// per track, and the free bytes of an empty volume.
type Expected = (FloppySize, u16, u8, u16, u8, u16, u16, u64);
const EXPECTED: [Expected; 5] = [
    (FloppySize::Kb360, 720, 2, 112, 0xFD, 2, 9, 354 * 1024),
    (FloppySize::Kb720, 1440, 2, 112, 0xF9, 3, 9, 713 * 1024),
    (FloppySize::Kb1200, 2400, 1, 224, 0xF9, 7, 15, 2371 * 512),
    (FloppySize::Kb1440, 2880, 1, 224, 0xF0, 9, 18, 2847 * 512),
    (FloppySize::Kb2880, 5760, 2, 240, 0xF0, 9, 36, 2863 * 1024),
];

#[test]
fn every_size_has_the_dos_geometry_and_opens_empty() {
    for (size, sectors, per_cluster, root, media, fat_sectors, per_track, free) in EXPECTED {
        let image = format_floppy(size, "my disk", 0x1234_ABCD).unwrap();
        assert_eq!(image.len(), usize::from(sectors) * 512, "{size:?}");
        let word = |at: usize| u16::from_le_bytes([image[at], image[at + 1]]);
        assert_eq!(word(11), 512);
        assert_eq!(image[13], per_cluster);
        assert_eq!((word(14), image[16]), (1, 2));
        assert_eq!((word(17), word(19), image[21]), (root, sectors, media));
        assert_eq!((word(22), word(24), word(26)), (fat_sectors, per_track, 2));
        assert_eq!(image[38], 0x29);
        assert_eq!(&image[39..43], &0x1234_ABCD_u32.to_le_bytes());
        assert_eq!(&image[43..62], b"MY DISK    FAT12   ");
        assert_eq!(&image[510..512], &[0x55, 0xAA]);
        let (label, entries) = scan(&image);
        assert_eq!(label.as_deref(), Some("MY DISK"), "{size:?}");
        assert!(entries.is_empty(), "{size:?}");
        let mut writer = writer(image);
        writer.check(&CancelToken::default()).unwrap();
        assert_eq!(writer.free_bytes(), free, "{size:?}");
    }
}

#[test]
fn a_file_and_a_folder_can_be_written_and_read_back() {
    let data: Vec<u8> = (0..5000_u32).map(|n| (n % 251) as u8).collect();
    for size in FloppySize::ALL {
        let mut writer = writer(format_floppy(size, "", 1).unwrap());
        writer.create_dir("Docs", UNIX_EPOCH).unwrap();
        writer
            .write_file(
                "Docs/Long file name.bin",
                &mut data.as_slice(),
                Some(data.len() as u64),
                FileOptions::new(UNIX_EPOCH),
                &CancelToken::default(),
            )
            .unwrap();
        writer.check(&CancelToken::default()).unwrap();
        let image = writer.into_inner().unwrap().into_inner();
        let (label, entries) = scan(&image);
        assert_eq!(label, None);
        let entry = entries
            .iter()
            .find(|entry| entry.path == "Docs/Long file name.bin")
            .unwrap();
        let volume = FatVolume::open(
            &mut Cursor::new(&image[..]),
            Region::whole(image.len() as u64),
            true,
        )
        .unwrap();
        let mut read = Vec::new();
        volume
            .file_reader(Cursor::new(&image[..]), entry.first_cluster, entry.size)
            .read_to_end(&mut read)
            .unwrap();
        assert_eq!(read, data, "{size:?}");
    }
}

#[test]
fn labels_follow_the_rules_of_fat() {
    assert_eq!(volume_label("").unwrap(), "");
    assert_eq!(volume_label("   ").unwrap(), "");
    assert_eq!(volume_label("backup 1   ").unwrap(), "BACKUP 1");
    assert_eq!(volume_label("a-b_c'd!()&").unwrap(), "A-B_C'D!()&");
    assert_eq!(volume_label("ABCDEFGHIJK").unwrap(), "ABCDEFGHIJK");
    assert_eq!(volume_label("ABCDEFGHIJKL"), Err(LabelError::TooLong));
    assert_eq!(volume_label(" x"), Err(LabelError::LeadingSpace));
    for bad in FORBIDDEN_IN_LABEL.chars() {
        assert_eq!(
            volume_label(&format!("a{bad}")),
            Err(LabelError::Character(bad))
        );
    }
    for bad in ["é", "a\tb", "a\0", "\u{7f}"] {
        assert_eq!(volume_label(bad), Err(LabelError::NotAscii), "{bad:?}");
    }
}

/// `fsck.fat -n` finds nothing, where it is installed. With `LCMD_FLOPPY_DIR`
/// set, the images are kept there to check them elsewhere.
#[test]
fn fsck_finds_nothing() {
    let keep = std::env::var_os("LCMD_FLOPPY_DIR").map(std::path::PathBuf::from);
    let temporary = tempfile::tempdir().unwrap();
    let directory = keep.unwrap_or_else(|| temporary.path().to_path_buf());
    for size in FloppySize::ALL {
        for label in ["", "lcmd test"] {
            let path = directory.join(format!("{size:?}-{}.img", label.len()));
            std::fs::write(&path, format_floppy(size, label, 42).unwrap()).unwrap();
            match std::process::Command::new("fsck.fat")
                .arg("-n")
                .arg(&path)
                .output()
            {
                Ok(output) => assert!(
                    output.status.success(),
                    "{size:?} {label:?}: {}",
                    String::from_utf8_lossy(&output.stdout)
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    eprintln!("fsck.fat is not installed: not checked");
                }
                Err(error) => panic!("{error}"),
            }
        }
    }
}

proptest! {
    #[test]
    fn any_label_is_refused_or_stored(label in ".{0,16}") {
        match format_floppy(FloppySize::Kb360, &label, 0) {
            Ok(image) => {
                let stored = volume_label(&label).unwrap();
                prop_assert!(stored.len() <= MAX_LABEL_CHARS);
                let (read, entries) = scan(&image);
                prop_assert!(entries.is_empty());
                if !stored.is_empty() && stored != "NO NAME" {
                    prop_assert_eq!(read, Some(stored));
                }
            }
            Err(error) => prop_assert!(!error.to_string().is_empty()),
        }
    }
}
