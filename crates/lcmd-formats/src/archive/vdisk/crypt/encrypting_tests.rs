//! Writing into unlocked LUKS volumes below the archive layer, on the bare
//! LUKS fixtures (password `secret`): `luks1.img` (AES-CBC-ESSIV:SHA256,
//! 512-byte sectors), `luks2-pbkdf2.img` (AES-XTS-plain64, 512-byte
//! sectors) and `luks2-argon2id.img` (AES-CBC-plain64, 4096-byte sectors).
//!
//! The same change made on the decrypted volume in plain gives, byte for
//! byte, the volume the encrypted one decrypts to afterwards; nothing
//! outside the payload (the header and keyslots) is ever written; a change
//! interrupted at every write leaves the volume unlockable and its FAT
//! readable and safe to change (or refused because its FAT copies differ);
//! ciphers that cannot encrypt are refused before anything is written; a
//! LUKS volume on a striped logical volume and a FAT logical volume inside a
//! LUKS volume take changes through `ArchiveVfs`.
//!
//! The same for the `BitLocker` fixtures whose conversion is complete
//! (password `secret`: `bitlocker-xts128.img`, AES-XTS-128;
//! `bitlocker-elephant256.img`, AES-CBC-256 with the Elephant diffuser;
//! `bitlocker-cbc128-togo.img`, AES-CBC-128, `BitLocker` To Go), whose first
//! 16 sectors are stored where `BitLocker` moved them: neither the volume
//! header nor the metadata areas are ever written, and writes into them are
//! refused whole; volumes being converted or suspended get no writer.
#![allow(clippy::cast_possible_truncation)]

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use super::super::{DecryptingReader, Decryption, EncryptedVolume, SectorCipher};
use super::EncryptingDevice;
use crate::Password;
use crate::archive::ArchiveVfs;
use crate::archive::fat::write::{FatWriteError, FatWriter, UnsafeVolume};
use crate::archive::fat::{FatError, FatVolume, Limits, Region};
use crate::archive::vdisk::filesystem::{ScanLimits, VolumeDevice, VolumeWriter};
use crate::archive::vdisk::volume_manager::{MappedDevice, write_device};
use crate::archive::vdisk::{
    ContainerKind, DiskImage, DiskWriter, FileSystem, ImageFile, Layer, SharedDisk, Volume,
    identify, test_fixtures,
};
use crate::archive::writable::FileWrite;
use crate::location::{ArchivePath, Location};
use crate::vfs::{CancelToken, Vfs, WriteOpts};

/// The bare LUKS fixtures and their encryption sector sizes.
const FIXTURES: [(&str, u64); 3] = [
    ("luks1.img", 512),
    ("luks2-pbkdf2.img", 512),
    ("luks2-argon2id.img", 4096),
];

/// An image in memory whose writes (and syncs) fail once `budget` of them
/// were made: the failing write stores the whole `unit`s (encryption
/// sectors: a device writes them whole) of its first half (a torn write),
/// and everything after it fails.
#[derive(Clone)]
struct Failing {
    data: Arc<Mutex<Cursor<Vec<u8>>>>,
    budget: Arc<Mutex<usize>>,
    made: Arc<AtomicUsize>,
    torn: Arc<AtomicBool>,
    unit: u64,
}

impl Failing {
    fn new(bytes: Vec<u8>, budget: usize, unit: u64) -> Self {
        Self {
            data: Arc::new(Mutex::new(Cursor::new(bytes))),
            budget: Arc::new(Mutex::new(budget)),
            made: Arc::new(AtomicUsize::new(0)),
            torn: Arc::new(AtomicBool::new(false)),
            unit,
        }
    }

    fn contents(&self) -> Vec<u8> {
        self.data.lock().unwrap().get_ref().clone()
    }

    fn spend(&self) -> bool {
        self.made.fetch_add(1, Ordering::SeqCst);
        let mut budget = self.budget.lock().unwrap();
        match budget.checked_sub(1) {
            Some(left) => {
                *budget = left;
                true
            }
            None => false,
        }
    }
}

impl Read for Failing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.data.lock().unwrap().read(buffer)
    }
}

impl Seek for Failing {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.data.lock().unwrap().seek(from)
    }
}

impl Write for Failing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.spend() {
            return self.data.lock().unwrap().write(buffer);
        }
        if !self.torn.swap(true, Ordering::SeqCst) {
            let half = buffer.len() as u64 / 2;
            let len = half - half % self.unit;
            if len > 0 {
                self.data
                    .lock()
                    .unwrap()
                    .write_all(&buffer[..len as usize])?;
            }
        }
        Err(io::Error::other("interrupted"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Failing {
    fn sync(&mut self) -> io::Result<()> {
        if self.spend() {
            Ok(())
        } else {
            Err(io::Error::other("interrupted"))
        }
    }
}

/// The payload of the bare LUKS volume `bytes` and its key.
fn key(bytes: &[u8]) -> (Region, Decryption) {
    let len = bytes.len() as u64;
    let locked = super::super::luks::Luks
        .open(&mut Cursor::new(bytes), len)
        .unwrap();
    let decryption = locked
        .unlock(&mut Cursor::new(bytes), b"secret", &CancelToken::default())
        .unwrap();
    (locked.payload(), decryption)
}

/// The decrypted payload of `bytes`.
fn decrypted(bytes: &[u8], payload: Region, decryption: &Decryption) -> Vec<u8> {
    let mut out = Vec::new();
    DecryptingReader::new(Cursor::new(bytes), payload, decryption.clone())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn shared(file: &Failing, bytes: &[u8]) -> SharedDisk {
    let (image, _) = DiskImage::open(
        Cursor::new(bytes.to_vec()),
        bytes.len() as u64,
        ContainerKind::RAW,
    )
    .unwrap();
    let disk = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
    Arc::new(Mutex::new(disk))
}

/// The writer of the FAT volume on `device` (whose plain bytes are `plain`).
fn fat_writer(
    mut device: Box<dyn VolumeDevice>,
    plain: &[u8],
) -> Result<Box<dyn VolumeWriter>, String> {
    let region = Region::whole(plain.len() as u64);
    let FileSystem::Readable { driver, .. } = identify(&mut Cursor::new(plain), region).unwrap()
    else {
        panic!("no FAT volume");
    };
    let len = device.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    device.rewind().map_err(|e| e.to_string())?;
    driver
        .open_writer(
            device,
            len,
            ScanLimits {
                max_entries: 10_000,
                max_depth: 32,
            },
            &CancelToken::default(),
        )
        .map_err(|error| error.to_string())
}

/// Creates a folder, writes a file of `size` bytes into it, deletes
/// `Docs/notes.txt`, renames `README.TXT` and the folder, and syncs.
fn change(writer: &mut dyn VolumeWriter, size: usize) -> Result<(), String> {
    let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let data = pattern(size);
    writer
        .create_dir("Folder", now)
        .map_err(|e| e.to_string())?;
    writer
        .write_file(
            "Folder/data with a long name.bin",
            &mut data.as_slice(),
            Some(size as u64),
            FileWrite {
                now,
                overwrite: false,
            },
            &CancelToken::default(),
        )
        .map_err(|e| e.to_string())?;
    writer
        .remove_file("Docs/notes.txt")
        .map_err(|e| e.to_string())?;
    writer
        .rename("README.TXT", "Read me.txt")
        .map_err(|e| e.to_string())?;
    writer
        .rename("Folder", "Renamed")
        .map_err(|e| e.to_string())?;
    writer.sync().map_err(|e| e.to_string())
}

fn pattern(size: usize) -> Vec<u8> {
    (0..size).map(|i| ((i * 7 + 3) % 251) as u8).collect()
}

/// The LUKS image `original` after [`change`], interrupted after `budget`
/// writes, and how many writes it made.
fn changed(
    original: &[u8],
    size: usize,
    budget: usize,
    unit: u64,
) -> (Vec<u8>, Result<(), String>, usize) {
    let (payload, decryption) = key(original);
    let plain = decrypted(original, payload, &decryption);
    let file = Failing::new(original.to_vec(), budget, unit);
    let disk = shared(&file, original);
    let result = write_device(&disk, &[Layer::Decrypted(payload, decryption)])
        .map_err(|e| e.to_string())
        .and_then(|device| fat_writer(device, &plain))
        .and_then(|mut writer| change(writer.as_mut(), size));
    (file.contents(), result, file.made.load(Ordering::SeqCst))
}

/// The FAT volume `plain` after [`change`] made in plain.
fn plain_changed(plain: &[u8], size: usize) -> Vec<u8> {
    let file = Failing::new(plain.to_vec(), usize::MAX, 512);
    let disk = shared(&file, plain);
    let device = write_device(&disk, &[]).unwrap();
    let mut writer = fat_writer(device, plain).unwrap();
    change(writer.as_mut(), size).unwrap();
    file.contents()
}

/// The FAT volume `volume` is readable, and the FAT writer finds it safe to
/// change (the clusters lost) or refuses it because its FAT copies differ
/// (`None`).
fn assert_fat_safe(volume: &[u8], label: &str) -> Option<u64> {
    let region = Region::whole(volume.len() as u64);
    let cancel = CancelToken::default();
    let mut reader = Cursor::new(volume.to_vec());
    let fat = FatVolume::open(&mut reader, region, false)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    fat.scan(&mut reader, Limits::default(), &cancel, &mut |_| {
        Ok::<(), FatError>(())
    })
    .unwrap_or_else(|error| panic!("{label}: {error}"));
    match FatWriter::open(reader, region, false, Limits::default(), &cancel) {
        Ok(mut writer) => Some(u64::from(
            writer
                .check(&cancel)
                .unwrap_or_else(|error| panic!("{label}: {error}"))
                .lost,
        )),
        Err(FatWriteError::Unsafe(UnsafeVolume::FatCopiesDiffer)) => None,
        Err(error) => panic!("{label}: {error}"),
    }
}

/// Bytes outside the payload are as they were.
fn assert_outside_kept(before: &[u8], after: &[u8], payload: Region, label: &str) {
    let start = payload.offset as usize;
    let end = (payload.offset + payload.len) as usize;
    assert_eq!(before.len(), after.len(), "{label}");
    assert!(before[..start] == after[..start], "{label}: header changed");
    assert!(before[end..] == after[end..], "{label}: changed after");
}

#[test]
fn encrypted_volumes_decrypt_to_the_volume_a_plain_write_makes() {
    const SIZE: usize = 20_000;
    for (name, sector) in FIXTURES {
        let original = test_fixtures::vdisk(name);
        let (payload, decryption) = key(&original);
        let (after, result, _) = changed(&original, SIZE, usize::MAX, sector);
        result.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_outside_kept(&original, &after, payload, name);
        let plain = decrypted(&original, payload, &decryption);
        let expected = plain_changed(&plain, SIZE);
        assert!(
            decrypted(&after, payload, &decryption) == expected,
            "{name}: decrypts to something else"
        );
        assert_eq!(assert_fat_safe(&expected, name), Some(0));
        // Nothing of the new file is stored in plain.
        let data = pattern(SIZE);
        let piece = &data[4096..4096 + 64];
        assert!(
            !after.windows(64).any(|window| window == piece),
            "{name}: in plain"
        );
        // The volume still unlocks with its password.
        let (again, _) = key(&after);
        assert_eq!(again, payload);
    }
}

#[test]
fn interrupted_writes_leave_luks_volumes_readable() {
    const SIZE: usize = 20_000;
    for (name, sector) in FIXTURES {
        let original = test_fixtures::vdisk(name);
        let (payload, _) = key(&original);
        let (_, result, total) = changed(&original, SIZE, usize::MAX, sector);
        result.unwrap();
        assert!(total > 5, "{name}: {total} writes");
        for budget in 0..total {
            let label = format!("{name}: interrupted after {budget} of {total} writes");
            let (bytes, result, _) = changed(&original, SIZE, budget, sector);
            assert!(result.is_err(), "{label}");
            assert_outside_kept(&original, &bytes, payload, &label);
            let (_, again) = key(&bytes);
            assert_fat_safe(&decrypted(&bytes, payload, &again), &label);
        }
    }
}

#[test]
fn encrypting_devices_never_write_outside_the_payload() {
    for (name, sector) in FIXTURES {
        let original = test_fixtures::vdisk(name);
        let (payload, decryption) = key(&original);
        let plain = decrypted(&original, payload, &decryption);
        let file = Failing::new(original.clone(), usize::MAX, sector);
        let disk = shared(&file, &original);
        let mut device = write_device(&disk, &[Layer::Decrypted(payload, decryption.clone())])
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let len = device.seek(SeekFrom::End(0)).unwrap();
        assert_eq!(len, plain.len() as u64, "{name}");
        // Past the end, and across it: refused before anything is written.
        assert!(device.write(b"x").is_err(), "{name}");
        device.seek(SeekFrom::End(-2)).unwrap();
        assert_eq!(
            device.write(b"abcd").unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "{name}"
        );
        assert!(file.contents() == original, "{name}: changed");
        // Reads are the decrypted payload, from any offset.
        device.seek(SeekFrom::Start(0)).unwrap();
        let mut all = Vec::new();
        device.read_to_end(&mut all).unwrap();
        assert!(all == plain, "{name}");
        device.seek(SeekFrom::Start(1000)).unwrap();
        let mut some = [0; 100];
        device.read_exact(&mut some).unwrap();
        assert_eq!(some[..], plain[1000..1100], "{name}");
        // A write across an encryption sector boundary re-encrypts the two
        // sectors it touches, nothing else.
        let at = sector * 3 - 2;
        device.seek(SeekFrom::Start(at)).unwrap();
        device.write_all(b"abcd").unwrap();
        device.sync().unwrap();
        let after = file.contents();
        let first = (payload.offset + sector * 2) as usize;
        let end = first + 2 * sector as usize;
        assert!(original[..first] == after[..first], "{name}");
        assert!(original[end..] == after[end..], "{name}");
        assert!(original[first..end] != after[first..end], "{name}");
        let mut expected = plain.clone();
        expected[at as usize..at as usize + 4].copy_from_slice(b"abcd");
        assert!(
            decrypted(&after, payload, &decryption) == expected,
            "{name}"
        );
    }
}

/// A cipher that decrypts (as nothing) but cannot encrypt, or that
/// encrypts but refuses writes (a suspended `BitLocker` volume).
#[derive(Debug)]
struct ReadOnly {
    encrypts: bool,
}

impl SectorCipher for ReadOnly {
    fn decrypt(&self, _sector: u64, _data: &mut [u8]) {}

    fn can_encrypt(&self) -> bool {
        self.encrypts
    }

    fn encrypt(&self, _sector: u64, _data: &mut [u8]) -> bool {
        self.encrypts
    }

    fn write_refusal(&self) -> Option<&'static str> {
        self.encrypts.then_some("refused")
    }
}

#[test]
fn ciphers_that_cannot_encrypt_or_refuse_writes_are_refused() {
    let original = test_fixtures::vdisk("luks2-pbkdf2.img");
    let (payload, _) = key(&original);
    for encrypts in [false, true] {
        let decryption = Decryption {
            cipher: Arc::new(ReadOnly { encrypts }),
            sector_size: 512,
            iv_unit: 512,
            iv_offset: 0,
        };
        let file = Failing::new(original.clone(), usize::MAX, 512);
        let disk = shared(&file, &original);
        let error = write_device(&disk, &[Layer::Decrypted(payload, decryption)]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported, "{encrypts}");
    }
    // A payload that does not fit in the device below is refused too.
    let (_, decryption) = key(&original);
    let file = Failing::new(original.clone(), usize::MAX, 512);
    let disk = shared(&file, &original);
    let below = write_device(&disk, &[]).unwrap();
    let beyond = Region {
        offset: payload.offset,
        len: payload.len + 512,
    };
    assert!(EncryptingDevice::new(below, beyond, decryption).is_err());
}

/// A location inside the archive `image`.
fn at(image: &Path, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(image)),
        inner: ArchivePath(inner.into()),
    }
}

fn names(vfs: &ArchiveVfs, location: &Location) -> Vec<String> {
    let mut names = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        names.extend(
            chunk
                .iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })
    .unwrap_or_else(|error| panic!("{location}: {error}"));
    names.sort();
    names
}

/// The folder in `location` whose name contains `part`.
fn folder(vfs: &ArchiveVfs, location: &Location, part: &str) -> String {
    names(vfs, location)
        .into_iter()
        .find(|name| name.contains(part))
        .unwrap_or_else(|| panic!("no {part} in {location}"))
}

fn read(vfs: &ArchiveVfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// Through `ArchiveVfs`: the encrypted folder `locked` of `image` unlocks,
/// its FAT folder `fat` takes a folder, a file, a rename and a delete, and
/// they read back after the key is forgotten and the folder unlocked again.
fn change_through_the_archive(image: &Path, locked: &str, fat: &str, file: &str) {
    let vfs = ArchiveVfs::default();
    let unlock = |vfs: &ArchiveVfs| {
        vfs.check_password(
            &at(image, locked),
            &Password::new("secret"),
            &CancelToken::default(),
        )
        .unwrap();
    };
    unlock(&vfs);
    let inside = |path: &str| at(image, &format!("{fat}/{path}"));
    assert!(names(&vfs, &at(image, fat)).contains(&file.to_owned()));
    assert_eq!(vfs.info(&at(image, fat)).read_only, None);
    vfs.create_dir(&inside("New folder")).unwrap();
    let data = pattern(9_000);
    let mut writer = vfs
        .open_write(&inside("New folder/data.bin"), WriteOpts)
        .unwrap();
    writer.write_all(&data).unwrap();
    writer.flush().unwrap();
    drop(writer);
    vfs.rename(&inside(file), &inside("Renamed.txt")).unwrap();
    vfs.forget_passwords();
    names(&vfs, &at(image, ""));
    unlock(&vfs);
    assert!(names(&vfs, &at(image, fat)).contains(&"Renamed.txt".to_owned()));
    assert_eq!(read(&vfs, &inside("New folder/data.bin")), data);
    vfs.remove(&inside("Renamed.txt"), false).unwrap();
    assert!(!names(&vfs, &at(image, fat)).contains(&"Renamed.txt".to_owned()));
}

/// The logical volume named `name` of the image `bytes`.
fn logical(bytes: &[u8], name: &str) -> Volume {
    let (image, _) = DiskImage::open(
        Cursor::new(bytes.to_vec()),
        bytes.len() as u64,
        ContainerKind::RAW,
    )
    .unwrap();
    image
        .volumes
        .iter()
        .filter_map(|volume| volume.group.as_ref())
        .flat_map(|group| group.volumes.iter())
        .find(|volume| volume.folder.starts_with(&format!("{name} – ")))
        .unwrap()
        .clone()
}

#[test]
fn luks_volumes_on_logical_volumes_take_changes() {
    // luks2-pbkdf2.img written into the striped logical volume `stripes`.
    let mut bytes = test_fixtures::vdisk("lvm-striped.img");
    let luks = test_fixtures::vdisk("luks2-pbkdf2.img");
    let volume = logical(&bytes, "stripes");
    let [Layer::Logical(map)] = volume.layers.as_slice() else {
        panic!("not on the disk");
    };
    assert!(volume.region.len >= luks.len() as u64);
    let file = Failing::new(bytes.clone(), usize::MAX, 512);
    let mut device = MappedDevice::new(shared(&file, &bytes), map.clone(), volume.region).unwrap();
    device.write_all(&luks).unwrap();
    device.sync().unwrap();
    bytes = file.contents();
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("lvm.img");
    std::fs::write(&image, &bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let physical = folder(&vfs, &at(&image, ""), "LVM2");
    let encrypted = format!(
        "{physical}/{}",
        folder(&vfs, &at(&image, &physical), "stripes")
    );
    assert!(encrypted.contains("LUKS2"), "{encrypted}");
    change_through_the_archive(&image, &encrypted, &encrypted, "README.TXT");
}

#[test]
fn logical_volumes_in_luks_volumes_take_changes() {
    // lvm-luks.img: partition 1 is LUKS2 holding a physical volume; its
    // logical volume `ubuntu-lv` gets the FAT volume of luks1.img.
    let original = test_fixtures::vdisk("lvm-luks.img");
    let (image, _) = DiskImage::open(
        Cursor::new(original.clone()),
        original.len() as u64,
        ContainerKind::RAW,
    )
    .unwrap();
    let partition = image
        .volumes
        .iter()
        .find(|volume| volume.encryption().is_some())
        .unwrap()
        .clone();
    let region = partition.region;
    let volume = original[region.offset as usize..(region.offset + region.len) as usize].to_vec();
    let (inside, decryption) = key(&volume);
    let payload = Region {
        offset: region.offset + inside.offset,
        len: inside.len,
    };
    let plain = decrypted(&original, payload, &decryption);
    let lv = logical(&plain, "ubuntu-lv");
    let [Layer::Logical(map)] = lv.layers.as_slice() else {
        panic!("not in the payload");
    };
    let luks1 = test_fixtures::vdisk("luks1.img");
    let (fat_payload, fat_key) = key(&luks1);
    let fat = decrypted(&luks1, fat_payload, &fat_key);
    assert!(lv.region.len >= fat.len() as u64, "{}", lv.region.len);
    let file = Failing::new(original.clone(), usize::MAX, 512);
    let layers = [
        Layer::Decrypted(payload, decryption),
        Layer::Logical(map.clone()),
        Layer::Region(lv.region),
    ];
    let mut device = write_device(&shared(&file, &original), &layers).unwrap();
    device.write_all(&fat).unwrap();
    device.sync().unwrap();
    let bytes = file.contents();
    // Nothing outside the payload was written.
    assert_outside_kept(&original, &bytes, payload, "lvm-luks");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ubuntu.img");
    std::fs::write(&path, &bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let encrypted = folder(&vfs, &at(&path, ""), "LUKS2");
    vfs.check_password(
        &at(&path, &encrypted),
        &Password::new("secret"),
        &CancelToken::default(),
    )
    .unwrap();
    let fat_folder = format!(
        "{encrypted}/{}",
        folder(&vfs, &at(&path, &encrypted), "ubuntu-lv")
    );
    assert!(fat_folder.contains("FAT12"), "{fat_folder}");
    // The list of logical volumes stays read-only.
    assert!(vfs.info(&at(&path, &encrypted)).read_only.is_some());
    change_through_the_archive(&path, &encrypted, &fat_folder, "README.TXT");
}

// ---------------------------------------------------------------------------
// BitLocker.

/// The `BitLocker` fixtures whose conversion is complete.
const BITLOCKER: [&str; 3] = [
    "bitlocker-xts128.img",
    "bitlocker-elephant256.img",
    "bitlocker-cbc128-togo.img",
];
/// The size of their FAT volume: the moved header follows it (16 sectors),
/// then the three 64 KiB metadata areas.
const BITLOCKER_FAT: usize = 40 * 1024;
/// The file written by [`change`] into them (their FAT volume is small).
const BITLOCKER_FILE: usize = 3000;

/// The key of the `BitLocker` volume `bytes` (unlocked with `secret`, or
/// its clear key), unlocked once per fixture `name` (each unlock stretches
/// the password a million times).
fn bitlocker_key(name: &str, bytes: &[u8]) -> Decryption {
    static KEYS: Mutex<Vec<(String, Decryption)>> = Mutex::new(Vec::new());
    if let Some((_, key)) = KEYS.lock().unwrap().iter().find(|(known, _)| known == name) {
        return key.clone();
    }
    let key = bitlocker_unlock(bytes);
    KEYS.lock().unwrap().push((name.to_owned(), key.clone()));
    key
}

fn bitlocker_unlock(bytes: &[u8]) -> Decryption {
    let len = bytes.len() as u64;
    let locked = super::super::bitlocker::BitLocker
        .open(&mut Cursor::new(bytes), len)
        .unwrap();
    let password: &[u8] = if locked.needs_password() {
        b"secret"
    } else {
        b""
    };
    locked
        .unlock(&mut Cursor::new(bytes), password, &CancelToken::default())
        .unwrap()
}

/// The `BitLocker` image `original` (the fixture `name`) after [`change`],
/// interrupted after `budget` writes, and how many writes it made.
fn bitlocker_changed(
    name: &str,
    original: &[u8],
    budget: usize,
) -> (Vec<u8>, Result<(), String>, usize) {
    let payload = Region::whole(original.len() as u64);
    let decryption = bitlocker_key(name, original);
    let plain = decrypted(original, payload, &decryption);
    let file = Failing::new(original.to_vec(), budget, 512);
    let disk = shared(&file, original);
    let result = write_device(&disk, &[Layer::Decrypted(payload, decryption)])
        .map_err(|e| e.to_string())
        .and_then(|device| fat_writer(device, &plain))
        .and_then(|mut writer| change(writer.as_mut(), BITLOCKER_FILE));
    (file.contents(), result, file.made.load(Ordering::SeqCst))
}

/// The volume header and the zeros after it (the first 16 sectors), and the
/// metadata areas, are as they were.
fn assert_bitlocker_metadata_kept(before: &[u8], after: &[u8], label: &str) {
    let areas = BITLOCKER_FAT + 8192;
    assert_eq!(before.len(), after.len(), "{label}");
    assert!(before[..8192] == after[..8192], "{label}: header changed");
    assert!(
        before[areas..] == after[areas..],
        "{label}: metadata changed"
    );
}

#[test]
fn bitlocker_volumes_decrypt_to_the_volume_a_plain_write_makes() {
    for name in BITLOCKER {
        let original = test_fixtures::vdisk(name);
        let payload = Region::whole(original.len() as u64);
        let decryption = bitlocker_key(name, &original);
        let (after, result, _) = bitlocker_changed(name, &original, usize::MAX);
        result.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_bitlocker_metadata_kept(&original, &after, name);
        let plain = decrypted(&original, payload, &decryption);
        let expected = plain_changed(&plain, BITLOCKER_FILE);
        assert!(expected != plain, "{name}: nothing changed");
        assert!(
            decrypted(&after, payload, &decryption) == expected,
            "{name}: decrypts to something else"
        );
        assert_eq!(assert_fat_safe(&expected, name), Some(0));
        // Nothing of the new file is stored in plain.
        let data = pattern(BITLOCKER_FILE);
        let piece = &data[1000..1064];
        assert!(
            !after.windows(64).any(|window| window == piece),
            "{name}: in plain"
        );
        // The changed boot sector is stored where BitLocker moved it, and
        // the volume still unlocks with its password.
        assert!(
            after[BITLOCKER_FAT..BITLOCKER_FAT + 8192]
                != original[BITLOCKER_FAT..BITLOCKER_FAT + 8192]
        );
        assert!(
            decrypted(&after, payload, &bitlocker_unlock(&after)) == expected,
            "{name}"
        );
        if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
            std::fs::create_dir_all(&keep).unwrap();
            std::fs::write(Path::new(&keep).join(name), &after).unwrap();
        }
    }
}

#[test]
fn interrupted_writes_leave_bitlocker_volumes_readable() {
    for name in BITLOCKER {
        let original = test_fixtures::vdisk(name);
        let payload = Region::whole(original.len() as u64);
        let decryption = bitlocker_key(name, &original);
        let (_, result, total) = bitlocker_changed(name, &original, usize::MAX);
        result.unwrap();
        assert!(total > 5, "{name}: {total} writes");
        for budget in 0..total {
            let label = format!("{name}: interrupted after {budget} of {total} writes");
            let (bytes, result, _) = bitlocker_changed(name, &original, budget);
            assert!(result.is_err(), "{label}");
            // The metadata is untouched, so the password still opens it.
            assert_bitlocker_metadata_kept(&original, &bytes, &label);
            assert_fat_safe(&decrypted(&bytes, payload, &decryption), &label);
        }
    }
}

#[test]
fn bitlocker_devices_write_where_sectors_are_stored() {
    let name = "bitlocker-xts128.img";
    let original = test_fixtures::vdisk(name);
    let payload = Region::whole(original.len() as u64);
    let decryption = bitlocker_key(name, &original);
    let plain = decrypted(&original, payload, &decryption);
    let file = Failing::new(original.clone(), usize::MAX, 512);
    let disk = shared(&file, &original);
    let mut device = write_device(&disk, &[Layer::Decrypted(payload, decryption.clone())]).unwrap();
    assert_eq!(
        device.seek(SeekFrom::End(0)).unwrap(),
        original.len() as u64
    );
    // Reads are the decrypted volume, from any offset (the first sectors
    // from where they were moved).
    device.seek(SeekFrom::Start(0)).unwrap();
    let mut all = Vec::new();
    device.read_to_end(&mut all).unwrap();
    assert!(all == plain);
    device.seek(SeekFrom::Start(8000)).unwrap();
    let mut some = [0; 400];
    device.read_exact(&mut some).unwrap();
    assert_eq!(some[..], plain[8000..8400]);
    // Into the moved header's place or a metadata area, also in part, and
    // past the end: refused before anything is written.
    for (at, len) in [
        (BITLOCKER_FAT, 512),
        (BITLOCKER_FAT - 2, 4),
        (BITLOCKER_FAT + 8192, 1),
        (original.len() - 2, 2),
        (BITLOCKER_FAT - 512, 2048),
    ] {
        device.seek(SeekFrom::Start(at as u64)).unwrap();
        let error = device.write(&vec![0x55; len]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{at}");
        assert!(file.contents() == original, "{at}: changed");
    }
    // A write across sectors 0 and 1 changes only their moved copies; one
    // across sectors 15 and 16 the last moved one and the first in place.
    let mut expected = plain.clone();
    for (at, stored) in [
        (510, [BITLOCKER_FAT, BITLOCKER_FAT + 512]),
        (8190, [BITLOCKER_FAT + 15 * 512, 16 * 512]),
    ] {
        let before = file.contents();
        device.seek(SeekFrom::Start(at as u64)).unwrap();
        device.write_all(b"abcd").unwrap();
        device.sync().unwrap();
        let after = file.contents();
        for (index, (old, new)) in before.chunks(512).zip(after.chunks(512)).enumerate() {
            assert_eq!(
                old != new,
                stored.contains(&(index * 512)),
                "{at}: sector {index}"
            );
        }
        expected[at..at + 4].copy_from_slice(b"abcd");
    }
    let after = file.contents();
    assert!(decrypted(&after, payload, &decryption) == expected);
    assert_bitlocker_metadata_kept(&original, &after, name);
}

#[test]
fn bitlocker_volumes_being_converted_or_suspended_get_no_writer() {
    use super::super::bitlocker::{
        DECRYPTING_WRITE_MESSAGE, ENCRYPTING_WRITE_MESSAGE, PAUSED_WRITE_MESSAGE,
        SUSPENDED_WRITE_MESSAGE,
    };
    for (name, reason) in [
        ("bitlocker-xts256-partial.img", ENCRYPTING_WRITE_MESSAGE),
        ("bitlocker-elephant128-partial.img", PAUSED_WRITE_MESSAGE),
        ("bitlocker-cbc256-partial.img", DECRYPTING_WRITE_MESSAGE),
        ("bitlocker-cbc128-clear.img", SUSPENDED_WRITE_MESSAGE),
    ] {
        let original = test_fixtures::vdisk(name);
        let payload = Region::whole(original.len() as u64);
        let decryption = bitlocker_key(name, &original);
        let file = Failing::new(original.clone(), usize::MAX, 512);
        let disk = shared(&file, &original);
        let error = write_device(&disk, &[Layer::Decrypted(payload, decryption)]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported, "{name}");
        assert_eq!(error.to_string(), reason, "{name}");
        assert_eq!(file.made.load(Ordering::SeqCst), 0, "{name}");
    }
}
