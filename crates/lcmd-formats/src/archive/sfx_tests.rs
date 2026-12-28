use std::io::{Cursor, Write};

use proptest::prelude::*;

use super::*;
use crate::archive::squashfs_builder as builder;

const RAR4: &[u8] = include_bytes!("../../tests/fixtures/rar/rar4.rar");
const RAR5: &[u8] = include_bytes!("../../tests/fixtures/rar/rar5.rar");

/// A small Windows program: `MZ` and filler.
fn pe_stub(len: usize) -> Vec<u8> {
    let mut stub = b"MZ".to_vec();
    stub.resize(len, 0x90);
    stub
}

/// A small ELF program: the ELF magic and filler.
fn elf_stub(len: usize) -> Vec<u8> {
    let mut stub = b"\x7fELF".to_vec();
    stub.resize(len, 0);
    stub
}

/// The smallest 7z archive layout the start header check accepts: the
/// signature, version, start header (with its CRC) and a one-byte "next
/// header" right after it.
fn seven_zip() -> Vec<u8> {
    let mut fields = Vec::new();
    fields.extend_from_slice(&0_u64.to_le_bytes()); // next header offset
    fields.extend_from_slice(&1_u64.to_le_bytes()); // next header size
    fields.extend_from_slice(&crc32fast::hash(&[0]).to_le_bytes());
    let mut archive = SEVEN_ZIP_MAGIC.to_vec();
    archive.extend_from_slice(&[0, 4]);
    archive.extend_from_slice(&crc32fast::hash(&fields).to_le_bytes());
    archive.extend_from_slice(&fields);
    archive.push(0);
    archive
}

fn zip_archive() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("readme.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"hello world\n").unwrap();
    writer.finish().unwrap().into_inner()
}

fn joined(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

fn found(bytes: &[u8]) -> Option<Payload> {
    scan(&mut Cursor::new(bytes), bytes.len() as u64).unwrap()
}

#[test]
fn only_programs_are_scanned() {
    assert!(is_program(b"MZ\x90\x00"));
    assert!(is_program(b"\x7fELF\x02"));
    assert!(!is_program(b"PK\x03\x04"));
    assert!(!is_program(b""));
    // An archive that does not start like a program is no self-extractor,
    // even with a program inside.
    assert_eq!(found(&joined(&[b"data", &pe_stub(64), &seven_zip()])), None);
    assert_eq!(found(&seven_zip()), None);
}

#[test]
fn a_7z_archive_after_a_program_is_found_at_its_offset() {
    let stub = pe_stub(5000);
    assert_eq!(
        found(&joined(&[&stub, &seven_zip()])),
        Some(Payload::SevenZip { offset: 5000 })
    );
    let stub = elf_stub(777);
    assert_eq!(
        found(&joined(&[&stub, &seven_zip()])),
        Some(Payload::SevenZip { offset: 777 })
    );
}

#[test]
fn rar_archives_after_a_program_are_found_with_their_version() {
    assert_eq!(
        found(&joined(&[&elf_stub(4096), RAR5])),
        Some(Payload::Rar {
            offset: 4096,
            rar5: true
        })
    );
    assert_eq!(
        found(&joined(&[&pe_stub(300), RAR4])),
        Some(Payload::Rar {
            offset: 300,
            rar5: false
        })
    );
    assert_eq!(
        Payload::Rar {
            offset: 0,
            rar5: true
        }
        .seven_zip_type(),
        Some("rar5")
    );
}

/// An ELF header (64 or 32 bits, little- or big-endian) with a section
/// table of two entries at `table`, the second a section of 16 bytes at
/// `section`; an `AppImage` mark when `mark`.
fn elf(wide: bool, little: bool, table: usize, section: usize, mark: bool) -> Vec<u8> {
    let entry = if wide { 64 } else { 40 };
    let mut out = vec![0; (table + 2 * entry).max(section + 16)];
    out[..4].copy_from_slice(b"\x7fELF");
    out[4] = if wide { 2 } else { 1 };
    out[5] = if little { 1 } else { 2 };
    if mark {
        out[8..11].copy_from_slice(b"AI\x02");
    }
    let mut put = |at: usize, width: usize, value: usize| {
        let bytes = (value as u64).to_le_bytes();
        for (index, byte) in bytes.iter().enumerate().take(width) {
            let place = if little { index } else { width - 1 - index };
            out[at + place] = *byte;
        }
    };
    let word = if wide { 8 } else { 4 };
    put(if wide { 40 } else { 32 }, word, table);
    put(if wide { 58 } else { 46 }, 2, entry);
    put(if wide { 60 } else { 48 }, 2, 2);
    let second = table + entry;
    put(second + 4, 4, 1);
    put(second + if wide { 24 } else { 16 }, word, section);
    put(second + if wide { 32 } else { 20 }, word, 16);
    out
}

#[test]
fn a_squashfs_image_is_found_where_the_elf_file_ends() {
    let image = builder::sample();
    for (wide, little) in [(true, true), (true, false), (false, true), (false, false)] {
        // The section table last, and a section last.
        for (table, section) in [(5_000_000, 200), (100, 5_000_000)] {
            let program = elf(wide, little, table, section, true);
            // Past the range that is searched: only the headers lead there.
            assert!(program.len() as u64 > SCAN_LIMIT);
            let offset = program.len() as u64;
            assert_eq!(
                found(&joined(&[&program, &image])),
                Some(Payload::SquashFs { offset }),
                "{wide} {little} {table}"
            );
        }
    }
    // Padding between the two: the search finds it, in any program.
    let program = joined(&[&elf(true, true, 100, 300, false), &[0; 1000]]);
    let offset = program.len() as u64;
    assert_eq!(
        found(&joined(&[&program, &image])),
        Some(Payload::SquashFs { offset })
    );
    assert_eq!(
        found(&joined(&[&pe_stub(777), &image])),
        Some(Payload::SquashFs { offset: 777 })
    );
    // The magic alone, an image that is cut short, and a text.
    for decoy in [
        &b"hsqs"[..],
        &image[..200],
        b"hsqs is the magic of SquashFS",
    ] {
        assert_eq!(found(&joined(&[&program, decoy, &[0; 100]])), None);
    }
    assert_eq!(Payload::SquashFs { offset: 1 }.seven_zip_type(), None);
}

#[test]
fn appimages_without_squashfs_say_what_they_hold() {
    let program = elf(true, true, 100, 300, true);
    assert_eq!(
        found(&joined(&[&program, b"DWARFS\x02\x05", &[0; 200]])),
        Some(Payload::AppImage(UnreadableImage::DwarFs))
    );
    for rest in [&[][..], &[1; 500]] {
        assert_eq!(
            found(&joined(&[&program, rest])),
            Some(Payload::AppImage(UnreadableImage::Unknown))
        );
    }
    // An ordinary program with the same bytes after it is no archive.
    let plain = elf(true, true, 100, 300, false);
    assert_eq!(
        found(&joined(&[&plain, b"DWARFS\x02\x05", &[0; 200]])),
        None
    );
}

#[test]
fn damaged_elf_headers_do_no_harm() {
    let image = builder::sample();
    let program = joined(&[&elf(true, true, 100, 300, true), &image]);
    for at in 4..64 {
        for value in [0, 1, 0x7F, 0xFF] {
            let mut damaged = program.clone();
            damaged[at] = value;
            // Whatever the headers say, the search still finds the image.
            assert!(
                matches!(found(&damaged), Some(Payload::SquashFs { .. })),
                "{at} {value}"
            );
        }
    }
}

#[test]
fn a_zip_archive_after_a_program_is_found_from_its_end() {
    assert_eq!(
        found(&joined(&[&pe_stub(2000), &zip_archive()])),
        Some(Payload::Zip)
    );
    // Without a program before it, it is an ordinary ZIP archive.
    assert_eq!(found(&zip_archive()), None);
}

#[test]
fn signature_bytes_without_a_valid_header_are_passed_over() {
    // The 7-Zip and RAR extraction programs hold the signatures as data: a
    // decoy with a wrong CRC comes before the real archive.
    let mut decoy = seven_zip();
    decoy[8] ^= 0xFF;
    let mut rar_decoy = RAR5[..20].to_vec();
    rar_decoy[9] ^= 0xFF;
    let stub = joined(&[&pe_stub(100), &decoy, &rar_decoy, &[0; 50]]);
    let offset = stub.len() as u64;
    assert_eq!(
        found(&joined(&[&stub, &seven_zip()])),
        Some(Payload::SevenZip { offset })
    );
    assert_eq!(found(&joined(&[&pe_stub(100), &decoy, &rar_decoy])), None);
}

#[test]
fn truncated_or_damaged_payloads_are_not_archives() {
    // The 7z header points past the end of the file.
    let mut archive = seven_zip();
    archive.pop();
    assert_eq!(found(&joined(&[&pe_stub(64), &archive])), None);
    // A RAR main header cut short.
    assert_eq!(found(&joined(&[&pe_stub(64), &RAR5[..10]])), None);
    // A ZIP end record whose central directory is not where it says.
    let mut zip = zip_archive();
    let at = zip.len() - 22 + 12;
    zip[at] = zip[at].wrapping_add(1);
    assert_eq!(found(&joined(&[&pe_stub(64), &zip])), None);
    // Programs alone.
    assert_eq!(found(&pe_stub(10_000)), None);
    assert_eq!(found(b"MZ"), None);
}

#[test]
fn signatures_beyond_the_scan_limit_are_not_looked_for() {
    let stub = pe_stub(usize::try_from(SCAN_LIMIT).unwrap());
    assert_eq!(found(&joined(&[&stub, &seven_zip()])), None);
    let stub = pe_stub(usize::try_from(SCAN_LIMIT).unwrap() - 1);
    assert_eq!(
        found(&joined(&[&stub, &seven_zip()])),
        Some(Payload::SevenZip {
            offset: SCAN_LIMIT - 1
        })
    );
}

/// Counts the bytes read, to check that scanning a huge program stays bounded.
struct Counting<R> {
    inner: R,
    read: u64,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.read += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for Counting<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.inner.seek(from)
    }
}

/// An endless program: every byte past the magic is a decoy RAR signature.
struct Decoys;

impl Read for Decoys {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        for (index, byte) in buffer.iter_mut().enumerate() {
            *byte = b"Rar!\x1a\x07\x01\x00"[index % 8];
        }
        if let Some(magic) = buffer.get_mut(..2) {
            magic.copy_from_slice(b"MZ");
        }
        Ok(buffer.len())
    }
}

impl Seek for Decoys {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Ok(0)
    }
}

#[test]
fn a_huge_program_full_of_decoys_is_scanned_in_bounded_reads() {
    let mut reader = Counting {
        inner: Decoys,
        read: 0,
    };
    assert_eq!(scan(&mut reader, 1 << 40).unwrap(), None);
    // The ZIP tail, the header of the program and the scan window, each chunk with its lookahead.
    let chunks = SCAN_LIMIT / CHUNK as u64;
    let bound = ZIP_TAIL + ELF_HEADER as u64 + chunks * (CHUNK + LOOKAHEAD) as u64;
    assert!(reader.read <= bound, "{} > {bound}", reader.read);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn scanning_never_panics(
        stub in prop::collection::vec(any::<u8>(), 0..2048),
        tail in prop::collection::vec(any::<u8>(), 0..512),
        claimed in any::<u64>(),
    ) {
        let bytes = joined(&[b"MZ", &stub, RAR5, &stub, &seven_zip(), &tail]);
        let _ = scan(&mut Cursor::new(&bytes), bytes.len() as u64);
        // A size larger than the data: reads end early, no panic.
        let _ = scan(&mut Cursor::new(&bytes), claimed);
        let mut flipped = joined(&[b"\x7fELF", &stub, &zip_archive()]);
        if let Some(byte) = flipped.get_mut(stub.len() / 2 + 4) {
            *byte ^= 0x55;
        }
        let _ = scan(&mut Cursor::new(&flipped), flipped.len() as u64);
    }
}
