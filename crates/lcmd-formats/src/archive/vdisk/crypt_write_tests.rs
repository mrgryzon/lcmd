//! Writing into encrypted disk images: LUKS-encrypted QCOW2 images (made by
//! qemu-img) and VDI images encrypted as `VirtualBox` encrypts them (made by
//! `vdi_crypt.py`), unlocked with the password `secret`.
//!
//! The same change made on the decrypted disk as a raw image gives, byte for
//! byte, the disk the encrypted image decrypts to afterwards (so new clusters
//! and blocks are encrypted with the IVs the reader decrypts them with, and
//! copied clusters are re-encrypted for their new place); nothing written
//! is in plain; interrupted writes leave the QCOW2 image consistent but for
//! leaks, the VDI block table without entries to unwritten blocks and the
//! decrypted FAT volume safe to change; internal snapshots of an encrypted
//! image keep their disks, also when its refcounts are rebuilt first; the
//! legacy AES encryption and locked images refuse writers.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images and the raw disks
//! they must decrypt to in `DIR`, for `qemu-img compare` with the password
//! and `vdi_crypt.py --decrypt`.
use std::path::Path;

use super::super::container::Siblings;
use super::super::crypt::{self, Decryption, LockedImage};
use super::super::qcow2::AES_WRITE_MESSAGE;
use super::super::{FILE_SYSTEMS, open_disk, open_disk_with};
use super::*;

const LUKS: &str = "qcow2-luks-gpt.qcow2";
const AES: &str = "qcow2-aes-gpt.qcow2";
const XTS256: &str = "vdi-xts256.vdi";
const XTS128: &str = "vdi-xts128.vdi";
const VBOX: &str = "vdi-crypt.vbox";
const COPIED: u64 = 1 << 63;
const OFFSET_MASK: u64 = 0x00FF_FFFF_FFFF_FE00;

/// The lock of an encrypted image and the key it unlocks to.
#[derive(Clone)]
struct Key {
    lock: Arc<dyn LockedImage>,
    decryption: Decryption,
}

/// The key of the encrypted QCOW2 image `bytes` (its lock is in the image).
fn qcow2_key(bytes: &[u8]) -> Key {
    let disk = open_disk(
        &mut Cursor::new(bytes),
        bytes.len() as u64,
        super::super::qcow2::QCOW2,
    )
    .unwrap();
    unlock(&disk, bytes)
}

/// The key of the VDI fixture `name` (its lock is in the machine file next
/// to it).
fn vdi_key(name: &str) -> Key {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(dir.path().join(VBOX), fixtures::vdisk(VBOX)).unwrap();
    let bytes = fixtures::vdisk(name);
    std::fs::write(&path, &bytes).unwrap();
    let siblings = Siblings::of(&path).unwrap();
    let disk = open_disk_with(
        &mut Cursor::new(&bytes),
        bytes.len() as u64,
        super::super::ContainerKind::VDI,
        Some(&siblings),
    )
    .unwrap();
    unlock(&disk, &bytes)
}

fn unlock(disk: &Disk, bytes: &[u8]) -> Key {
    let lock = disk.lock().expect("an encrypted image").clone();
    let decryption = lock
        .unlock(
            disk,
            &mut Cursor::new(bytes),
            b"secret",
            &CancelToken::default(),
        )
        .unwrap();
    Key { lock, decryption }
}

/// The fixture `name` and its key.
fn fixture(name: &str) -> (Vec<u8>, Key) {
    let bytes = fixtures::vdisk(name);
    let key = if name.to_ascii_lowercase().ends_with(".vdi") {
        vdi_key(name)
    } else {
        qcow2_key(&bytes)
    };
    (bytes, key)
}

/// The disk of the encrypted image `bytes`, unlocked with `key` (a VDI opened
/// without its machine file is not locked: the lock is added).
fn unlocked(bytes: &[u8], key: &Key) -> Disk {
    let kind = probe(
        &bytes[..1024],
        &bytes[bytes.len() - 512..],
        bytes.len() as u64,
    )
    .unwrap();
    let disk = open_disk(&mut Cursor::new(bytes), bytes.len() as u64, kind).unwrap();
    let disk = if disk.lock().is_some() {
        disk
    } else {
        disk.locked(key.lock.clone())
    };
    disk.unlocked(key.decryption.clone())
}

/// The decrypted disk of `bytes`.
fn plain(bytes: &[u8], key: &Key) -> Vec<u8> {
    let mut out = Vec::new();
    unlocked(bytes, key)
        .reader(Cursor::new(bytes))
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// The unlocked disk of `bytes` and its first FAT volume.
fn unlocked_volume(bytes: &[u8], key: &Key) -> (Disk, Volume) {
    let disk = unlocked(bytes, key);
    let kind = probe(
        &bytes[..1024],
        &bytes[bytes.len() - 512..],
        bytes.len() as u64,
    )
    .unwrap();
    let (image, _) = DiskImage::from_disk(
        Cursor::new(bytes.to_vec()),
        kind,
        disk.clone(),
        FILE_SYSTEMS,
    )
    .unwrap();
    let volume = image
        .volumes
        .into_iter()
        .find(|volume| {
            volume
                .file_system
                .name()
                .is_some_and(|name| name.starts_with("FAT"))
        })
        .unwrap();
    (disk, volume)
}

/// [`changed`] for the encrypted image `original` unlocked with `key`.
fn sealed_changed(
    original: &[u8],
    key: &Key,
    size: usize,
    budget: usize,
) -> (Vec<u8>, Result<(), String>, usize) {
    let (disk, volume) = unlocked_volume(original, key);
    let file = Failing::new(original.to_vec(), budget);
    let result = fat_writer_on(file.clone(), original.len() as u64, &disk, &volume)
        .and_then(|mut writer| change(writer.as_mut(), size));
    (file.contents(), result, file.made.load(Ordering::SeqCst))
}

/// The decrypted disks of the internal snapshots of the QCOW2 image `bytes`.
fn sealed_snapshots(bytes: &[u8], key: &Key) -> Vec<Vec<u8>> {
    let disk = unlocked(bytes, key);
    let mut image = Cursor::new(bytes);
    let list = disk.snapshots(&mut image).unwrap();
    list.iter()
        .map(|snapshot| {
            let mut out = Vec::new();
            disk.snapshot(snapshot, &mut image)
                .unwrap()
                .reader(Cursor::new(bytes))
                .read_to_end(&mut out)
                .unwrap();
            out
        })
        .collect()
}

/// Whether `haystack` holds the 64 bytes of `needle` from byte 4096 on (a
/// piece of the written file, in plain).
fn holds_plain(haystack: &[u8], needle: &[u8]) -> bool {
    let piece = &needle[4096..4096 + 64];
    haystack.windows(piece.len()).any(|window| window == piece)
}

fn keep(name: &str, bytes: &[u8]) {
    if let Some(dir) = std::env::var_os("LCMD_KEEP_IMAGES") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(Path::new(&dir).join(name), bytes).unwrap();
    }
}

fn set_be64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_be_bytes());
}

fn cluster_of(bytes: &[u8]) -> usize {
    1 << be32(bytes, 20)
}

fn clear_copied(bytes: &mut [u8], l1: usize, l2: usize) {
    set_be64(bytes, l1, be64(bytes, l1) & !COPIED);
    for index in 0..cluster_of(bytes) / 8 {
        let entry = l2 + index * 8;
        set_be64(bytes, entry, be64(bytes, entry) & !COPIED);
    }
}

/// The QCOW2 image `bytes` (without snapshots) with an internal snapshot of
/// its current state, as `qemu-img snapshot -c` makes it (a copy of the L1
/// table and the snapshot table at the end, the COPIED flags cleared), and
/// the dirty bit with every refcount block wiped: the writer rebuilds the
/// refcounts (counting the LUKS header too) before it copies the shared
/// clusters (decrypting them for their old place, encrypting them for the
/// new one).
fn dirty_with_snapshot(mut bytes: Vec<u8>) -> Vec<u8> {
    let size = cluster_of(&bytes);
    let l1 = usize::try_from(be64(&bytes, 40)).unwrap();
    let entries = be32(&bytes, 36) as usize;
    bytes.resize(bytes.len().next_multiple_of(size), 0);
    let table = bytes.len();
    let copy = table + size;
    bytes.resize(copy + (entries * 8).next_multiple_of(size), 0);
    for slot in 0..entries {
        let entry = be64(&bytes, l1 + slot * 8);
        let l2 = usize::try_from(entry & OFFSET_MASK).unwrap();
        set_be64(&mut bytes, l1 + slot * 8, entry & !COPIED);
        set_be64(&mut bytes, copy + slot * 8, entry & OFFSET_MASK);
        if l2 != 0 {
            clear_copied(&mut bytes, l1 + slot * 8, l2);
        }
    }
    set_be64(&mut bytes, table, copy as u64);
    bytes[table + 8..table + 12].copy_from_slice(&u32::try_from(entries).unwrap().to_be_bytes());
    bytes[table + 12..table + 16].copy_from_slice(&[0, 1, 0, 1]);
    bytes[table + 36..table + 40].copy_from_slice(&16_u32.to_be_bytes());
    let disk_size = be64(&bytes, 24);
    set_be64(&mut bytes, table + 48, disk_size);
    bytes[table + 56] = b'1';
    bytes[table + 57] = b's';
    bytes[60..64].copy_from_slice(&1_u32.to_be_bytes());
    set_be64(&mut bytes, 64, table as u64);
    // Dirty, its refcounts stale.
    bytes[79] |= 1;
    let refcounts = usize::try_from(be64(&bytes, 48)).unwrap();
    for slot in 0..be32(&bytes, 56) as usize * size / 8 {
        let block = usize::try_from(be64(&bytes, refcounts + slot * 8)).unwrap();
        if block != 0 {
            bytes[block..block + size].fill(0);
        }
    }
    bytes
}

/// The encrypted images written by the tests: label, image, key.
fn images() -> Vec<(String, Vec<u8>, Key)> {
    let mut all = Vec::new();
    for name in [LUKS, XTS256, XTS128] {
        let (bytes, key) = fixture(name);
        all.push((name.to_owned(), bytes, key));
    }
    let (bytes, key) = fixture(LUKS);
    all.push((
        "qcow2-luks-snapshot-dirty.qcow2".to_owned(),
        dirty_with_snapshot(bytes),
        key,
    ));
    all
}

#[test]
fn encrypted_images_decrypt_to_the_disk_a_plain_write_makes() {
    const SIZE: usize = 150_000;
    for (name, original, key) in images() {
        let before = plain(&original, &key);
        // The same change on the decrypted disk, as a raw image.
        let (raw_image, raw_volume) = open(&before);
        let raw = Failing::new(before.clone(), usize::MAX);
        fat_writer(raw.clone(), before.len() as u64, &raw_image, &raw_volume)
            .and_then(|mut writer| change(writer.as_mut(), SIZE))
            .unwrap();
        let expected = raw.contents();
        assert!(expected != before, "{name}: nothing changed");

        let (written, result, _) = sealed_changed(&original, &key, SIZE, usize::MAX);
        result.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(plain(&written, &key) == expected, "{name}: decrypted disk");
        // Nothing of the new file is in plain in the image.
        let data: Vec<u8> = (0..SIZE).map(|i| u8::try_from(i % 251).unwrap()).collect();
        assert!(holds_plain(&expected, &data), "{name}: the raw disk");
        assert!(!holds_plain(&written, &data), "{name}: written in plain");
        if written.starts_with(b"QFI\xfb") {
            assert_eq!(written[79] & 1, 0, "{name}: still dirty");
            assert_eq!(
                qcow2_check::check(&written),
                qcow2_check::Check::default(),
                "{name}"
            );
            // Snapshots keep their (decrypted) disks.
            for snapshot in sealed_snapshots(&written, &key) {
                assert!(snapshot == before, "{name}: a snapshot changed");
            }
        } else {
            let (_, unreferenced) = check_block_table(&written, &name).unwrap();
            assert!(!unreferenced, "{name}");
        }
        assert_eq!(assert_fat_safe(&plain(&written, &key), &name), Some(0));
        keep(&name, &written);
        keep(&format!("{name}.expected.raw"), &expected);
    }
}

#[test]
fn interrupted_writes_into_encrypted_images_leave_them_safe() {
    const SIZE: usize = 100_000;
    for (name, original, key) in images() {
        let snapshots = if original.starts_with(b"QFI\xfb") {
            sealed_snapshots(&original, &key)
        } else {
            Vec::new()
        };
        let (_, result, total) = sealed_changed(&original, &key, SIZE, usize::MAX);
        result.unwrap();
        assert!(total > 10, "{name}: {total} writes");
        // Interrupted at every write and sync.
        for budget in 0..total {
            let label = format!("{name}: interrupted after {budget} of {total} writes");
            let (bytes, result, _) = sealed_changed(&original, &key, SIZE, budget);
            assert!(result.is_err(), "{label}");
            if bytes.starts_with(b"QFI\xfb") {
                if bytes[79] & 1 == 1 && bytes[48..60] == original[48..60] {
                    // Interrupted before its refcounts were rebuilt.
                    assert!(bytes[..64] == original[..64], "{label}");
                } else {
                    let check = qcow2_check::check(&bytes);
                    assert!(check.errors.is_empty(), "{label}: {check:?}");
                }
                assert!(
                    sealed_snapshots(&bytes, &key) == snapshots,
                    "{label}: the snapshots changed"
                );
            } else {
                check_block_table(&bytes, &label).unwrap();
            }
            assert_fat_safe(&plain(&bytes, &key), &label);
        }
    }
}

#[test]
fn writes_in_place_re_encrypt_only_the_sectors_they_change() {
    // A write into the middle of a sector and across two sectors: the
    // neighbouring bytes keep their (decrypted) values, the image changes
    // only in the sectors written.
    for name in [LUKS, XTS256] {
        let (original, key) = fixture(name);
        let disk = unlocked(&original, &key);
        let before = plain(&original, &key);
        let file = Failing::new(original.clone(), usize::MAX);
        let mut writer = DiskWriter::open(Box::new(file.clone()), original.len() as u64, &disk)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        // The first FAT sectors of the partition at 1 MiB: allocated.
        let at = (1 << 20) + 700;
        writer.seek(SeekFrom::Start(at)).unwrap();
        writer.write_all(b"in place").unwrap();
        writer.seek(SeekFrom::Start(at + 320)).unwrap();
        writer.write_all(&[0xAB; 600]).unwrap();
        writer.sync().unwrap();
        let after = file.contents();
        let mut expected = before.clone();
        let start = usize::try_from(at).unwrap();
        expected[start..start + 8].copy_from_slice(b"in place");
        expected[start + 320..start + 920].fill(0xAB);
        assert!(plain(&after, &key) == expected, "{name}");
        // The QCOW2 cluster is written in place: the image changed only in
        // the whole sectors around the write (the VDI's 512-byte blocks
        // after the boot sector are new).
        let changed: Vec<usize> = (0..original.len() / 512)
            .filter(|sector| original[sector * 512..][..512] != after[sector * 512..][..512])
            .collect();
        if name == LUKS {
            assert_eq!(after.len(), original.len(), "{name}");
            assert!(
                (2..=3).contains(&changed.len()),
                "{name}: sectors {changed:?}"
            );
        }
        // Reading through the writer gives the same bytes.
        let mut back = [0; 8];
        writer.seek(SeekFrom::Start(at)).unwrap();
        writer.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"in place");
    }
}

#[test]
fn legacy_aes_and_locked_images_refuse_writers() {
    let bytes = fixtures::vdisk(AES);
    let key = qcow2_key(&bytes);
    let disk = unlocked(&bytes, &key);
    assert!(matches!(
        disk.write_support(),
        WriteSupport::ReadOnly(AES_WRITE_MESSAGE)
    ));
    let file = Failing::new(bytes.clone(), usize::MAX);
    let error = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &disk).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Legacy AES-encrypted QCOW2 images are read-only (QEMU no longer writes them)"
    );
    assert!(file.contents() == bytes);
    // Locked images (LUKS QCOW2, VDI) are read-only until unlocked.
    for name in [LUKS, XTS256] {
        let (bytes, key) = fixture(name);
        let locked = open_disk(
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            probe(
                &bytes[..1024],
                &bytes[bytes.len() - 512..],
                bytes.len() as u64,
            )
            .unwrap(),
        )
        .unwrap();
        let locked = if locked.lock().is_some() {
            locked
        } else {
            locked.locked(key.lock.clone())
        };
        assert!(matches!(
            locked.write_support(),
            WriteSupport::ReadOnly(crypt::IMAGE_WRITE_MESSAGE)
        ));
        let file = Failing::new(bytes.clone(), usize::MAX);
        assert!(DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &locked).is_err());
        assert!(file.contents() == bytes, "{name}");
        assert!(matches!(
            locked.unlocked(key.decryption).write_support(),
            WriteSupport::Writable(_)
        ));
    }
}

#[test]
fn qcow2_writers_refuse_keys_that_do_not_match_the_image() {
    // An unencrypted image with a key, and the LUKS image with the IVs of
    // the legacy encryption: refused before anything is written.
    let (luks, key) = fixture(LUKS);
    let plain_image = fixtures::vdisk("qcow2-v3.qcow2");
    let disk = open_disk(
        &mut Cursor::new(&plain_image),
        plain_image.len() as u64,
        super::super::qcow2::QCOW2,
    )
    .unwrap()
    .locked(key.lock.clone())
    .unlocked(key.decryption.clone());
    let file = Failing::new(plain_image.clone(), usize::MAX);
    assert!(DiskWriter::open(Box::new(file.clone()), plain_image.len() as u64, &disk).is_err());
    assert!(file.contents() == plain_image);
    let disk = open_disk(
        &mut Cursor::new(&luks),
        luks.len() as u64,
        super::super::qcow2::QCOW2,
    )
    .unwrap();
    let writable = disk.unlocked(key.decryption.clone()).write_support();
    assert!(matches!(writable, WriteSupport::Writable(_)));
    let logical = Disk::new(disk.size, disk.map().clone())
        .writable(writable)
        .with_decryption(key.decryption);
    let file = Failing::new(luks.clone(), usize::MAX);
    assert!(DiskWriter::open(Box::new(file.clone()), luks.len() as u64, &logical).is_err());
    assert!(file.contents() == luks);
}

/// The fixtures written by the corruption test, with their keys (derived
/// once).
fn keyed_fixtures() -> &'static [(Vec<u8>, Key)] {
    static FIXTURES: std::sync::OnceLock<Vec<(Vec<u8>, Key)>> = std::sync::OnceLock::new();
    FIXTURES.get_or_init(|| [LUKS, XTS256, XTS128].into_iter().map(fixture).collect())
}

/// Opens the damaged image `bytes`, unlocks it with `key` and makes the
/// change in its first FAT volume: every step may fail, none may panic.
fn try_change(bytes: &[u8], key: &Key) -> Result<(), String> {
    let len = bytes.len() as u64;
    if bytes.len() < 1024 {
        return Err("short".to_owned());
    }
    let kind = probe(&bytes[..1024], &bytes[bytes.len() - 512..], len).ok_or("no container")?;
    let disk = open_disk(&mut Cursor::new(bytes), len, kind).map_err(|e| e.to_string())?;
    let disk = if disk.lock().is_some() {
        disk
    } else {
        disk.locked(key.lock.clone())
    };
    let disk = disk.unlocked(key.decryption.clone());
    let (image, _) = DiskImage::from_disk(
        Cursor::new(bytes.to_vec()),
        kind,
        disk.clone(),
        FILE_SYSTEMS,
    )
    .map_err(|e| e.to_string())?;
    let volume = image
        .volumes
        .into_iter()
        .find(|volume| {
            volume
                .file_system
                .name()
                .is_some_and(|name| name.starts_with("FAT"))
        })
        .ok_or("no FAT volume")?;
    let file = Failing::new(bytes.to_vec(), usize::MAX);
    fat_writer_on(file, len, &disk, &volume).and_then(|mut writer| change(writer.as_mut(), 20_000))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Writes into encrypted images whose metadata (header, tables,
    /// refcounts: the first 64 KiB) has random bytes, or that are cut short,
    /// fail or succeed, never panic.
    #[test]
    fn writes_into_damaged_encrypted_images_never_panic(
        which in 0..3_usize,
        flips in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..12),
        cut in proptest::option::of(any::<prop::sample::Index>()),
    ) {
        let (original, key) = &keyed_fixtures()[which];
        let mut bytes = original.clone();
        let metadata = bytes.len().min(64 << 10);
        for (at, value) in flips {
            bytes[at.index(metadata)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        let _ = try_change(&bytes, key);
    }
}
