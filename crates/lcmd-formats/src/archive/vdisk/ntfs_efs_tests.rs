//! Files encrypted with EFS (`ntfs-efs.img`, made by `ntfs_tree.py efs` with
//! `efs_make.py` and checked with ntfs-3g's `ntfsdecrypt`): decrypted with the
//! certificate of a user or of a recovery agent, at any offset; without a
//! fitting certificate their reads fail and name who they are encrypted for;
//! damaged key lists and data fail only their files.
#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;

use proptest::prelude::*;

use super::super::crypt::efs::load_pkcs12;
use super::tests::{find, read, scan, sha256};
use super::*;
use crate::archive::vdisk::test_fixtures as fixtures;

fn volume() -> Vec<u8> {
    fixtures::vdisk("ntfs-efs.img")
}

/// The files of the fixture and the SHA-256 of their data (`path:stream`
/// for a named stream).
fn digests() -> Vec<(&'static str, &'static str)> {
    include_str!("../../../tests/fixtures/vdisk/ntfs-efs.sha256")
        .lines()
        .map(|line| line.split_once("  ").expect("digest  path"))
        .map(|(digest, path)| (path, digest))
        .collect()
}

fn digest(path: &str) -> &'static str {
    digests()
        .into_iter()
        .find(|(file, _)| *file == path)
        .expect("a digest")
        .1
}

/// The certificates of `names` (`user`, `recovery`, `stranger`).
pub(super) fn certificates(names: &[&str]) -> Arc<Certificates> {
    let certificates = Arc::new(Certificates::default());
    for name in names {
        let password = match *name {
            "user" => "Zażółć user",
            "recovery" => "recovery password",
            _ => "stranger password",
        };
        let bytes = fixtures::vdisk(&format!("efs-{name}.pfx"));
        certificates.add(load_pkcs12(&bytes, password, &CancelToken::default()).unwrap());
    }
    certificates
}

fn ntfs(volume: &[u8]) -> NtfsFs {
    NtfsFs::open(&mut Cursor::new(volume), volume.len() as u64).unwrap()
}

/// The volume read with the certificates of `names`.
fn with(volume: &[u8], names: &[&str]) -> Arc<dyn VolumeFs> {
    ntfs(volume)
        .with_certificates(&certificates(names))
        .expect("NTFS reads EFS files")
}

/// The named stream `name` of the file `path`.
fn read_stream(
    fs: &dyn VolumeFs,
    volume: &[u8],
    entries: &[VolumeEntry],
    path: &str,
    name: &str,
) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    fs.open_stream(
        Box::new(Cursor::new(volume)),
        find(entries, path).file,
        name,
    )?
    .read_to_end(&mut data)?;
    Ok(data)
}

/// The users a certificate error names, or a panic.
fn needed(result: io::Result<Vec<u8>>) -> Vec<String> {
    let error = result.expect_err("needs a certificate");
    CertificateNeeded::of_io(&error)
        .unwrap_or_else(|| panic!("not a certificate error: {error}"))
        .users
        .clone()
}

#[test]
fn encrypted_files_are_listed_with_their_sizes() {
    let volume = volume();
    let fs = ntfs(&volume);
    let entries = scan(&fs, &volume);
    for (path, size) in [
        ("Secret/aes.txt", 9000),
        ("Secret/3des.bin", 5000),
        ("Secret/desx.txt", 700),
        ("Secret/empty.txt", 0),
        ("Secret/stranger.txt", 600),
    ] {
        let entry = find(&entries, path);
        assert_eq!(entry.kind, VolumeEntryKind::File, "{path}");
        assert_eq!(entry.size, size, "{path}");
    }
    // The stream of the keys is not a data stream.
    let extended = fs
        .extended(
            &mut Cursor::new(&volume),
            find(&entries, "Secret/streams.txt").file,
        )
        .unwrap();
    let names: Vec<_> = extended.streams().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["note"]);
}

#[test]
fn without_a_certificate_reads_say_who_the_file_is_for() {
    let volume = volume();
    let fs = ntfs(&volume);
    let entries = scan(&fs, &volume);
    let read = |path: &str| read(&fs, &volume, find(&entries, path));
    assert_eq!(needed(read("Secret/aes.txt")), ["lcmd user"]);
    assert_eq!(needed(read("Secret/stranger.txt")), ["lcmd stranger"]);
    // Recovery agents are not named.
    assert_eq!(needed(read("Secret/recovery only.txt")), ["lcmd stranger"]);
    assert_eq!(
        needed(read_stream(
            &fs,
            &volume,
            &entries,
            "Secret/streams.txt",
            "note"
        )),
        ["lcmd user"]
    );
    // Empty and plain files need none.
    assert_eq!(read("Secret/empty.txt").unwrap(), b"");
    assert_eq!(read("plain.txt").unwrap(), b"not encrypted\n");
    // The error says so (translated).
    let error = read("Secret/aes.txt").unwrap_err();
    assert!(error.to_string().contains("lcmd user"), "{error}");
}

#[test]
fn the_user_certificate_decrypts_aes_3des_and_desx() {
    let volume = volume();
    let fs = with(&volume, &["user"]);
    let entries = scan(fs.as_ref(), &volume);
    for path in [
        "Secret/aes.txt",
        "Secret/3des.bin",
        "Secret/desx.txt",
        "Secret/streams.txt",
        "Secret/empty.txt",
    ] {
        let entry = find(&entries, path);
        let data = read(fs.as_ref(), &volume, entry).unwrap();
        assert_eq!(data.len() as u64, entry.size, "{path}");
        assert_eq!(sha256(&data), digest(path), "{path}");
    }
    let note = read_stream(fs.as_ref(), &volume, &entries, "Secret/streams.txt", "note").unwrap();
    assert_eq!(sha256(&note), digest("Secret/streams.txt:note"));
    assert!(note.starts_with(b"a note in a named stream"));
    // Files for others still need theirs.
    let read = |path: &str| read(fs.as_ref(), &volume, find(&entries, path));
    assert_eq!(needed(read("Secret/stranger.txt")), ["lcmd stranger"]);
    assert_eq!(needed(read("Secret/recovery only.txt")), ["lcmd stranger"]);
}

#[test]
fn the_recovery_agent_decrypts_what_it_recovers() {
    let volume = volume();
    let fs = with(&volume, &["recovery"]);
    let entries = scan(fs.as_ref(), &volume);
    for path in [
        "Secret/aes.txt",
        "Secret/3des.bin",
        "Secret/recovery only.txt",
    ] {
        let data = read(fs.as_ref(), &volume, find(&entries, path)).unwrap();
        assert_eq!(sha256(&data), digest(path), "{path}");
    }
    // desx.txt has no recovery field.
    let desx = read(fs.as_ref(), &volume, find(&entries, "Secret/desx.txt"));
    assert_eq!(needed(desx), ["lcmd user"]);
}

#[test]
fn certificates_added_later_are_used() {
    let volume = volume();
    let certificates = Arc::new(Certificates::default());
    let fs = ntfs(&volume).with_certificates(&certificates).unwrap();
    let entries = scan(fs.as_ref(), &volume);
    let entry = find(&entries, "Secret/stranger.txt");
    assert!(read(fs.as_ref(), &volume, entry).is_err());
    certificates.add(
        load_pkcs12(
            &fixtures::vdisk("efs-stranger.pfx"),
            "stranger password",
            &CancelToken::default(),
        )
        .unwrap(),
    );
    let data = read(fs.as_ref(), &volume, entry).unwrap();
    assert_eq!(sha256(&data), digest("Secret/stranger.txt"));
    // Forgotten: needed again.
    certificates.clear();
    assert_eq!(needed(read(fs.as_ref(), &volume, entry)), ["lcmd stranger"]);
}

#[test]
fn a_damaged_key_list_fails_only_its_file() {
    let volume = volume();
    let fs = with(&volume, &["user", "recovery", "stranger"]);
    let entries = scan(fs.as_ref(), &volume);
    let error = read(fs.as_ref(), &volume, find(&entries, "Secret/damaged.txt")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
    assert!(CertificateNeeded::of_io(&error).is_none());
    assert!(error.to_string().contains("damaged"), "{error}");
    for (path, digest) in digests() {
        if path == "Secret/damaged.txt" || path.contains(':') {
            continue;
        }
        let data = read(fs.as_ref(), &volume, find(&entries, path)).unwrap();
        assert_eq!(sha256(&data), digest, "{path}");
    }
}

#[test]
fn encrypted_files_read_at_any_offset() {
    let volume = volume();
    let fs = ntfs(&volume);
    let fs = NtfsFs {
        certificates: Some(certificates(&["user"])),
        ..fs
    };
    let entries = scan(&fs, &volume);
    for path in ["Secret/aes.txt", "Secret/3des.bin", "Secret/desx.txt"] {
        let entry = find(&entries, path);
        let whole = read(&fs, &volume, entry).unwrap();
        let mut reader = fs
            .open_data(Box::new(Cursor::new(volume.clone())), entry.file, None)
            .unwrap()
            .0;
        let size = entry.size;
        for offset in [
            0,
            1,
            511,
            512,
            513,
            1023,
            4097,
            size - 1,
            size,
            size + 10,
            3,
            2000,
        ] {
            assert_eq!(reader.seek(SeekFrom::Start(offset)).unwrap(), offset);
            let mut read = Vec::new();
            reader.by_ref().take(700).read_to_end(&mut read).unwrap();
            let from = (offset as usize).min(whole.len());
            let to = (from + 700).min(whole.len());
            assert!(read == whole[from..to], "{path} at {offset}");
        }
    }
}

/// Where the value of the `$EFS` stream of the file `path` starts in the
/// volume (found by its header, which is unique: it holds digests).
fn efs_value(volume: &[u8], path: &str) -> usize {
    let fs = ntfs(volume);
    let entries = scan(&fs, volume);
    let file = find(&entries, path).file;
    let mut cursor = Cursor::new(volume);
    let mut reader = Volume::new(&mut cursor, fs.len, fs.geometry);
    let parts = fs.file_parts(&mut reader, file).unwrap();
    let part = parts
        .parts
        .iter()
        .find(|part| part.kind == LOGGED_UTILITY_STREAM)
        .expect("an $EFS attribute");
    let attribute = parts.attribute(part).unwrap();
    let value = reader.value(&attribute, MAX_EFS).unwrap().unwrap();
    let head = &value[..0x4C];
    let found: Vec<usize> = volume
        .windows(head.len())
        .enumerate()
        .filter(|(_, window)| *window == head)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(found.len(), 1, "{path}");
    found[0]
}

#[test]
fn damaged_key_lists_are_refused() {
    let original = volume();
    let at = efs_value(&original, "Secret/aes.txt");
    // The header length, both array offsets, the offset of the data
    // decryption fields, the offset of the recovery fields.
    for changes in [
        &[(0, 8_u32)][..],
        &[(0x40, 0), (0x44, 0)],
        &[(0x40, 0xFFFF_FF00)],
        &[(0x44, 3)],
    ] {
        let mut volume = original.clone();
        for &(offset, value) in changes {
            volume[at + offset..at + offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let fs = with(&volume, &["user", "recovery"]);
        let entries = scan(fs.as_ref(), &volume);
        let error = read(fs.as_ref(), &volume, find(&entries, "Secret/aes.txt")).unwrap_err();
        assert_eq!(
            error.kind(),
            io::ErrorKind::InvalidData,
            "{changes:?}: {error}"
        );
        // The other files are not touched.
        let data = read(fs.as_ref(), &volume, find(&entries, "Secret/desx.txt")).unwrap();
        assert_eq!(sha256(&data), digest("Secret/desx.txt"));
    }
}

#[test]
fn a_damaged_wrapped_key_is_not_a_key() {
    let mut volume = volume();
    let at = efs_value(&volume, "Secret/desx.txt");
    // The last byte of the stream: inside the encrypted key of the only
    // field.
    let length = le32(&volume, at) as usize;
    // Not a byte the update sequence of a file record replaces.
    assert!(!matches!((at + length - 1) % 512, 510 | 511));
    volume[at + length - 1] ^= 0x55;
    let fs = with(&volume, &["user"]);
    let entries = scan(fs.as_ref(), &volume);
    let error = read(fs.as_ref(), &volume, find(&entries, "Secret/desx.txt")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Damage anywhere in the key list of a file neither panics nor reads
    /// past the bounds; other files still read.
    #[test]
    fn damaged_key_lists_never_panic(
        changes in proptest::collection::vec((0_usize..800, any::<u8>()), 1..12),
    ) {
        let mut volume = volume();
        let at = efs_value(&volume, "Secret/aes.txt");
        for (offset, byte) in changes {
            volume[at + offset] = byte;
        }
        let fs = with(&volume, &["user"]);
        let entries = scan(fs.as_ref(), &volume);
        let _ = read(fs.as_ref(), &volume, find(&entries, "Secret/aes.txt"));
        let data = read(fs.as_ref(), &volume, find(&entries, "Secret/desx.txt")).unwrap();
        prop_assert_eq!(sha256(&data), digest("Secret/desx.txt"));
    }
}
