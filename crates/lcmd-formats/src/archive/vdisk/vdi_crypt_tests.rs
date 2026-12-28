//! VDI images encrypted by `VirtualBox`: the fixtures made by `vdi_crypt.py`
//! (password `secret`, see the fixtures' README), synthetic images and key
//! stores built here (normal and fixed VDIs with 1 MiB blocks, SHA-1, short
//! digests), the machine file reader, and hostile input.
#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read};
use std::path::Path;

use aes::cipher::KeyInit;
use aes::{Aes128, Aes256};
use proptest::prelude::*;
use xts_mode::{Xts128, get_tweak_default};

use super::super::container::ContainerKind;
use super::super::test_builder::{
    VDI_DIFFERENCING, VDI_FIXED, VDI_NORMAL, VboxMedium, uuid_text, vbox_file, vdi, vdi_child,
};
use super::super::tests::mbr_disk;
use super::super::{DiskImage, Scheme, open_disk_with, test_fixtures};
use super::*;
use crate::archive::vdisk::crypt::{self, IMAGE_WRITE_MESSAGE};
use crate::archive::vdisk::device::{HiddenEncryption, WriteSupport};
use crate::archive::vdisk::vdi::MAY_BE_ENCRYPTED_MESSAGE;

const VDI: ContainerKind = ContainerKind::VDI;
const XTS256: &str = "vdi-xts256.vdi";
const XTS128: &str = "vdi-xts128.vdi";
const VBOX: &str = "vdi-crypt.vbox";

/// Writes `files` (name, bytes) into `dir` (creating folders).
fn put(dir: &Path, files: &[(&str, &[u8])]) {
    for (name, bytes) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

/// Opens the image `name` of `dir` with its siblings.
fn open_in(dir: &Path, name: &str) -> Result<Disk, DiskError> {
    let path = dir.join(name);
    let bytes = std::fs::read(&path).unwrap();
    let siblings = Siblings::of(&path).unwrap();
    open_disk_with(
        &mut Cursor::new(&bytes),
        bytes.len() as u64,
        VDI,
        Some(&siblings),
    )
}

fn unlock_disk(disk: &Disk, bytes: &[u8], password: &str) -> Result<Disk, UnlockError> {
    let lock = disk.lock().expect("an encrypted image").clone();
    let decryption = lock.unlock(
        disk,
        &mut Cursor::new(bytes),
        password.as_bytes(),
        &CancelToken::default(),
    )?;
    Ok(disk.unlocked(decryption))
}

fn read_disk(disk: &Disk, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    disk.reader(Cursor::new(bytes))
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// The fixtures in a VM folder: `VM/vdi-crypt.vbox` with both images.
fn vm_folder(dir: &Path) {
    put(
        dir,
        &[
            (&format!("VM/{VBOX}"), &test_fixtures::vdisk(VBOX)),
            (&format!("VM/{XTS256}"), &test_fixtures::vdisk(XTS256)),
            (&format!("VM/{XTS128}"), &test_fixtures::vdisk(XTS128)),
        ],
    );
}

#[test]
fn fixtures_open_with_the_password_from_their_machine_file() {
    let dir = tempfile::tempdir().unwrap();
    vm_folder(dir.path());
    let mut disks = Vec::new();
    for (name, lock_name, note) in [
        (XTS256, "AES-XTS-256", "Encrypted (AES-XTS-256)"),
        (XTS128, "AES-XTS-128", "Encrypted (AES-XTS-128)"),
    ] {
        let path = format!("VM/{name}");
        let bytes = std::fs::read(dir.path().join(&path)).unwrap();
        let disk = open_in(dir.path(), &path).unwrap();
        let lock = disk.lock().expect("locked").clone();
        assert_eq!(lock.name(), lock_name);
        assert_eq!(lock.note(), Some(note));
        assert_eq!(lock.iv_numbers(), IvNumbers::Logical);
        assert_eq!(disk.size, 2 << 20);
        assert!(matches!(
            disk.write_support(),
            WriteSupport::ReadOnly(IMAGE_WRITE_MESSAGE)
        ));
        let fact = |label: &str| {
            lock.facts()
                .into_iter()
                .find(|fact| fact.label == label)
                .map(|fact| fact.value)
        };
        assert_eq!(fact("Key store").as_deref(), Some(VBOX));
        assert_eq!(fact("Key ID").as_deref(), Some("Crypt VM"));
        assert_eq!(fact("Version").as_deref(), Some("1.0"));
        assert_eq!(
            fact("Key derivation").as_deref(),
            Some("PBKDF2-SHA256, 2000 rounds")
        );
        // Not readable before it is unlocked.
        let Err(DiskError::Refused(refusal)) = DiskImage::from_disk(
            Cursor::new(&bytes),
            VDI,
            disk.clone(),
            super::super::FILE_SYSTEMS,
        ) else {
            panic!("{name}: opened without a password");
        };
        assert_eq!(refusal.category, Category::Encrypted);
        assert_eq!(refusal.message, crypt::LOCKED_IMAGE_MESSAGE);

        for wrong in ["", "wrong", "Secret", "secret ", "secre"] {
            assert!(
                matches!(
                    unlock_disk(&disk, &bytes, wrong),
                    Err(UnlockError::WrongPassword)
                ),
                "{name}: {wrong:?}"
            );
        }
        // VirtualBox reads the password up to a NUL.
        let unlocked = unlock_disk(&disk, &bytes, "secret\0ignored").unwrap();
        assert!(unlocked.lock().is_none());
        // Writable once unlocked (new blocks encrypted).
        assert!(matches!(
            unlocked.write_support(),
            WriteSupport::Writable(_)
        ));
        let (image, _) = DiskImage::from_disk(
            Cursor::new(&bytes),
            VDI,
            unlocked.clone(),
            super::super::FILE_SYSTEMS,
        )
        .unwrap();
        assert_eq!(image.scheme, Some(Scheme::Gpt), "{name}");
        let plain = read_disk(&unlocked, &bytes);
        assert_eq!(&plain[512..520], b"EFI PART", "{name}");
        disks.push(plain);
    }
    // Both hold the same disk.
    assert!(disks[0] == disks[1]);
    // Debug output never shows the password.
    let text = format!(
        "{:?}",
        open_in(dir.path(), &format!("VM/{XTS256}")).unwrap()
    );
    assert!(!text.contains("secret"), "{text}");
}

#[test]
fn cancelling_stops_the_key_derivation() {
    let dir = tempfile::tempdir().unwrap();
    vm_folder(dir.path());
    let path = format!("VM/{XTS256}");
    let bytes = std::fs::read(dir.path().join(&path)).unwrap();
    let disk = open_in(dir.path(), &path).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = disk
        .lock()
        .unwrap()
        .unlock(&disk, &mut Cursor::new(&bytes), b"secret", &cancel);
    assert!(matches!(
        result,
        Err(UnlockError::Disk(DiskError::Cancelled))
    ));
}

#[test]
fn the_machine_file_may_be_in_the_parent_folder() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        &[
            (&format!("VM/{VBOX}"), &test_fixtures::vdisk(VBOX)),
            (&format!("VM/Disks/{XTS256}"), &test_fixtures::vdisk(XTS256)),
        ],
    );
    let disk = open_in(dir.path(), &format!("VM/Disks/{XTS256}")).unwrap();
    let lock = disk.lock().expect("found one folder up");
    assert!(
        lock.facts()
            .iter()
            .any(|fact| fact.label == "Key store" && fact.value == format!("../{VBOX}"))
    );
    // Two levels up is too far: a plain disk (that shows no partition table).
    put(
        dir.path(),
        &[(
            &format!("VM/Disks/deeper/{XTS256}"),
            &test_fixtures::vdisk(XTS256),
        )],
    );
    let disk = open_in(dir.path(), &format!("VM/Disks/deeper/{XTS256}")).unwrap();
    assert!(disk.lock().is_none());
}

#[test]
fn without_a_machine_file_the_image_opens_unencrypted() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), &[(XTS256, &test_fixtures::vdisk(XTS256))]);
    let disk = open_in(dir.path(), XTS256).unwrap();
    assert!(disk.lock().is_none());
    // No siblings (inside an archive): the same.
    let bytes = test_fixtures::vdisk(XTS256);
    let disk = open_disk_with(&mut Cursor::new(&bytes), bytes.len() as u64, VDI, None).unwrap();
    assert!(disk.lock().is_none());
    // A machine file of other images: the same.
    let other = r#"<?xml version="1.0"?>
<VirtualBox xmlns="http://www.virtualbox.org/"><Machine name="x"><MediaRegistry><HardDisks>
<HardDisk uuid="{00000000-1111-2222-3333-444444444444}" location="x.vdi" format="VDI">
<Property name="CRYPT/KeyStore" value="U0NORQAB"/></HardDisk></HardDisks></MediaRegistry></Machine></VirtualBox>"#;
    put(dir.path(), &[("Other.vbox", other.as_bytes())]);
    let disk = open_in(dir.path(), XTS256).unwrap();
    assert!(disk.lock().is_none());
    assert_may_be_encrypted(&disk);
    // A machine file registering another UUID without encryption: the same.
    let plain_other = r#"<VirtualBox><HardDisks><HardDisk uuid="{00000000-1111-2222-3333-444444444444}" location="vdi-xts256.vdi"/></HardDisks></VirtualBox>"#;
    put(dir.path(), &[("Other.vbox", plain_other.as_bytes())]);
    let disk = open_in(dir.path(), XTS256).unwrap();
    assert!(disk.lock().is_none());
    assert_may_be_encrypted(&disk);
}

/// `disk` is read-only because it may be encrypted without saying so.
#[track_caller]
fn assert_may_be_encrypted(disk: &Disk) {
    assert_eq!(
        disk.hidden_encryption(),
        HiddenEncryption::Possible(MAY_BE_ENCRYPTED_MESSAGE)
    );
    assert!(matches!(
        disk.write_support(),
        WriteSupport::ReadOnly(MAY_BE_ENCRYPTED_MESSAGE)
    ));
}

/// Without a machine file that registers it, an encrypted VDI (its content
/// noise) is read-only, also as an image copied alone or inside an archive;
/// one whose content shows a partition table or a file system is writable.
#[test]
fn images_nothing_tells_about_are_read_only_unless_their_content_is_plain() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), &[(XTS256, &test_fixtures::vdisk(XTS256))]);
    assert_may_be_encrypted(&open_in(dir.path(), XTS256).unwrap());
    let bytes = test_fixtures::vdisk(XTS128);
    let disk = open_disk_with(&mut Cursor::new(&bytes), bytes.len() as u64, VDI, None).unwrap();
    assert_may_be_encrypted(&disk);
    // The same images decrypted (what VirtualBox shows the guest): plain.
    let dek: Vec<u8> = (0..64_u8).map(|byte| byte ^ 0x5C).collect();
    let mbr = mbr_disk().bytes;
    let fat = crate::archive::fat::test_builder::FatBuilder::floppy()
        .file("README.TXT", b"hello")
        .build()
        .bytes;
    for (label, content, plain) in [
        ("MBR", mbr.clone(), true),
        ("bare FAT", fat, true),
        // No block with data: nothing shows it is plain.
        ("empty", vec![0; 2 << 20], false),
        // An MBR whose boot signature is missing.
        (
            "no signature",
            {
                let mut bytes = mbr.clone();
                bytes[510] = 0;
                bytes
            },
            false,
        ),
    ] {
        for kind in [VDI_NORMAL, VDI_FIXED] {
            let built = vdi(&content, 1 << 20, kind).bytes;
            let disk =
                open_disk_with(&mut Cursor::new(&built), built.len() as u64, VDI, None).unwrap();
            if plain {
                assert_eq!(
                    disk.hidden_encryption(),
                    HiddenEncryption::RuledOut,
                    "{label}"
                );
                assert!(
                    matches!(disk.write_support(), WriteSupport::Writable(_)),
                    "{label}"
                );
            } else {
                assert_may_be_encrypted(&disk);
            }
            // Encrypted, the same content is noise.
            let encrypted = encrypted_vdi(&content, 1 << 20, kind, &dek, &[0x5C; 16]);
            let disk = open_disk_with(
                &mut Cursor::new(&encrypted),
                encrypted.len() as u64,
                VDI,
                None,
            )
            .unwrap();
            assert_may_be_encrypted(&disk);
        }
    }
}

#[test]
fn a_registration_without_a_key_store_in_the_image_folder_decides() {
    let dir = tempfile::tempdir().unwrap();
    vm_folder(dir.path());
    let bytes = test_fixtures::vdisk(XTS256);
    let uuid = guid_text(bytes[UUID_AT..UUID_AT + 16].try_into().unwrap());
    // The image folder registers the image without encryption (a stale
    // machine file one folder up still has a key store).
    let plain = format!(
        r#"<VirtualBox><HardDisks><HardDisk uuid="{{{uuid}}}" location="a.vdi"/></HardDisks></VirtualBox>"#
    );
    put(
        dir.path(),
        &[
            (&format!("VM/Disks/{XTS256}"), &bytes),
            ("VM/Disks/Plain.vbox", plain.as_bytes()),
        ],
    );
    assert!(
        open_in(dir.path(), &format!("VM/Disks/{XTS256}"))
            .unwrap()
            .lock()
            .is_none()
    );
    // With a key id only: refused, the diagnosis asks whether it is encrypted.
    let key_id = format!(
        r#"<VirtualBox><HardDisks><HardDisk uuid="{{{}}}" location="a.vdi">
        <Property name="CRYPT/KeyId" value="vm"/></HardDisk></HardDisks></VirtualBox>"#,
        uuid.to_lowercase()
    );
    // Registered without encryption: writable, whatever the content (noise
    // here, as the stale key store one folder up says).
    let disk = open_in(dir.path(), &format!("VM/Disks/{XTS256}")).unwrap();
    assert_eq!(disk.hidden_encryption(), HiddenEncryption::RuledOut);
    assert!(matches!(disk.write_support(), WriteSupport::Writable(_)));
    put(dir.path(), &[("VM/Disks/Plain.vbox", key_id.as_bytes())]);
    let Err(DiskError::Refused(refusal)) = open_in(dir.path(), &format!("VM/Disks/{XTS256}"))
    else {
        panic!("not refused");
    };
    assert_eq!(refusal.category, Category::Encrypted);
    assert_eq!(refusal.message, KEY_STORE_MISSING_MESSAGE);
    assert!(
        refusal
            .facts
            .iter()
            .any(|fact| fact.label == "Key ID" && fact.value == "vm")
    );
}

/// A key store (base64, with line breaks) protecting `dek` with `password`,
/// built as `vdKeyStoreCreate` does (independently of the reader), with the
/// key derivation `kdf` and `digest_len` digest bytes.
fn key_store(cipher: &str, kdf: &str, digest_len: usize, password: &[u8], dek: &[u8]) -> Vec<u8> {
    let dek_salt = [0x11; 32];
    let digest_salt = [0x22; 32];
    let derive = |secret: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]| match kdf {
        "PBKDF2-SHA1" => ::pbkdf2::pbkdf2_hmac::<sha1::Sha1>(secret, salt, rounds, out),
        _ => ::pbkdf2::pbkdf2_hmac::<sha2::Sha256>(secret, salt, rounds, out),
    };
    let mut digest = [0; 32];
    derive(dek, &digest_salt, 30, &mut digest[..digest_len]);
    let mut key = vec![0; dek.len()];
    derive(password, &dek_salt, 50, &mut key);
    let mut encrypted = dek.to_vec();
    xts_encrypt(&key, 0, &mut encrypted);
    let mut raw = Vec::new();
    raw.extend_from_slice(&MAGIC.to_le_bytes());
    raw.extend_from_slice(&VERSION.to_le_bytes());
    let mut name = [0; 32];
    name[..cipher.len()].copy_from_slice(cipher.as_bytes());
    raw.extend_from_slice(&name);
    let mut name = [0; 32];
    name[..kdf.len()].copy_from_slice(kdf.as_bytes());
    raw.extend_from_slice(&name);
    raw.extend_from_slice(&(dek.len() as u32).to_le_bytes());
    raw.extend_from_slice(&digest);
    raw.extend_from_slice(&(digest_len as u32).to_le_bytes());
    raw.extend_from_slice(&digest_salt);
    raw.extend_from_slice(&30_u32.to_le_bytes());
    raw.extend_from_slice(&dek_salt);
    raw.extend_from_slice(&50_u32.to_le_bytes());
    raw.extend_from_slice(&(encrypted.len() as u32).to_le_bytes());
    encrypted.resize(64, 0);
    raw.extend_from_slice(&encrypted);
    assert_eq!(raw.len(), KEY_STORE_BYTES);
    raw
}

fn encode(raw: &[u8]) -> String {
    let text = base64::engine::general_purpose::STANDARD.encode(raw);
    text.as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect::<Vec<_>>()
        .join("&#10;")
}

/// AES-XTS encryption of `data` in 512-byte units from unit `first` (one
/// unit when shorter), under `key` (32 or 64 bytes).
fn xts_encrypt(key: &[u8], first: u64, data: &mut [u8]) {
    let half = key.len() / 2;
    let unit = data.len().min(512);
    for (index, chunk) in (0_u64..).zip(data.chunks_mut(unit)) {
        let tweak = get_tweak_default(u128::from(first + index));
        if half == 16 {
            Xts128::new(
                Aes128::new_from_slice(&key[..half]).unwrap(),
                Aes128::new_from_slice(&key[half..]).unwrap(),
            )
            .encrypt_sector(chunk, tweak);
        } else {
            Xts128::new(
                Aes256::new_from_slice(&key[..half]).unwrap(),
                Aes256::new_from_slice(&key[half..]).unwrap(),
            )
            .encrypt_sector(chunk, tweak);
        }
    }
}

/// A machine file registering `uuid` with `store` (encoded).
fn machine_file(uuid: &[u8; 16], store: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<!-- a comment with <HardDisk> inside -->
<vbox:VirtualBox xmlns:vbox="http://www.virtualbox.org/" version="1.19-linux">
  <vbox:Machine name="M &amp; M">
    <vbox:MediaRegistry><vbox:HardDisks>
      <vbox:HardDisk uuid='{{{}}}' location="disk.vdi" format="VDI" type="Normal">
        <vbox:Description><![CDATA[<Property name="CRYPT/KeyStore" value="no"/>]]></vbox:Description>
        <vbox:Property name="CRYPT/KeyId" value="M &amp; M"/>
        <vbox:Property name = "CRYPT/KeyStore" value="{store}" />
        <vbox:Property name="Other" value="x"/>
      </vbox:HardDisk>
    </vbox:HardDisks></vbox:MediaRegistry>
  </vbox:Machine>
</vbox:VirtualBox>
"#,
        guid_text(uuid).to_lowercase()
    )
}

/// A synthetic encrypted VDI of `disk` (blocks of `block` bytes, `kind`)
/// with the DEK `dek`: the image bytes.
fn encrypted_vdi(disk: &[u8], block: usize, kind: u32, dek: &[u8], uuid: &[u8; 16]) -> Vec<u8> {
    let built = vdi(disk, block, kind);
    let mut bytes = built.bytes;
    bytes[UUID_AT..UUID_AT + 16].copy_from_slice(uuid);
    for (index, start) in built.blocks.iter().enumerate() {
        if let Some(start) = start {
            let logical = index * block;
            let len = block.min(disk.len() - logical);
            xts_encrypt(
                dek,
                (logical / 512) as u64,
                &mut bytes[*start..*start + len],
            );
        }
    }
    bytes
}

#[test]
fn synthetic_images_decrypt_with_every_variant() {
    let disk = mbr_disk().bytes;
    let uuid = [0x5A; 16];
    for (cipher, kdf, digest_len, kind, block) in [
        (
            "AES-XTS256-PLAIN64",
            "PBKDF2-SHA256",
            32,
            VDI_NORMAL,
            1 << 20,
        ),
        (
            "AES-XTS128-PLAIN64",
            "PBKDF2-SHA256",
            32,
            VDI_FIXED,
            1 << 20,
        ),
        ("AES-XTS256-PLAIN64", "PBKDF2-SHA1", 20, VDI_NORMAL, 4096),
        // A shorter digest: compared with zeros past it, as VirtualBox does.
        ("AES-XTS128-PLAIN64", "PBKDF2-SHA256", 16, VDI_FIXED, 65536),
    ] {
        let dek: Vec<u8> = (0..if cipher.contains("256") { 64 } else { 32 })
            .map(|byte: u8| byte ^ 0xA5)
            .collect();
        let dir = tempfile::tempdir().unwrap();
        let store = encode(&key_store(cipher, kdf, digest_len, b"pass", &dek));
        put(
            dir.path(),
            &[
                ("disk.vdi", &encrypted_vdi(&disk, block, kind, &dek, &uuid)),
                ("M.vbox", machine_file(&uuid, &store).as_bytes()),
            ],
        );
        let bytes = std::fs::read(dir.path().join("disk.vdi")).unwrap();
        let locked = open_in(dir.path(), "disk.vdi").unwrap();
        let lock = locked.lock().unwrap();
        assert!(
            lock.facts()
                .iter()
                .any(|fact| fact.label == "Key ID" && fact.value == "M & M")
        );
        assert!(matches!(
            unlock_disk(&locked, &bytes, "Pass"),
            Err(UnlockError::WrongPassword)
        ));
        let unlocked = unlock_disk(&locked, &bytes, "pass").unwrap();
        assert!(
            read_disk(&unlocked, &bytes) == disk,
            "{cipher} {kdf} {block}"
        );
        // No key material in Debug output.
        for text in [format!("{locked:?}"), format!("{unlocked:?}")] {
            let hex = dek[..8].iter().fold(String::new(), |hex, byte| {
                hex + format!("{byte:02x}").as_str()
            });
            assert!(!text.contains(&hex), "{text}");
            assert!(!text.contains(&format!("{:?}", &dek[..4])[1..12]), "{text}");
            assert!(!text.contains("pass"), "{text}");
        }
    }
}

/// A snapshot of an encrypted image has no key store of its own: the
/// machine file registers it as a child of its base, whose key store it
/// uses (its blocks are encrypted with the base's key). One password
/// unlocks the chain, and the key is derived once (`ChainKeys`).
#[test]
fn snapshots_of_an_encrypted_image_use_its_key_store() {
    use super::super::CONTAINERS;
    use super::super::parent::{ChainKeys, assemble, resolve};
    let dir = tempfile::tempdir().unwrap();
    let disk = mbr_disk().bytes;
    let dek: Vec<u8> = (0..64_u8).map(|byte| byte ^ 0x3C).collect();
    let base_uuid = [0x5A; 16];
    let child_uuid = [0x6B; 16];
    let block = 64 << 10;
    let base = encrypted_vdi(&disk, 1 << 20, VDI_NORMAL, &dek, &base_uuid);
    let writes = [
        (0x1_0000 + 77, vec![0xEE; 5000]),
        (block * 9, vec![0x11; 512]),
    ];
    let mut expected = disk.clone();
    for (at, data) in &writes {
        expected[*at..at + data.len()].copy_from_slice(data);
    }
    let mut child = vdi_child(
        &disk,
        block,
        VDI_DIFFERENCING,
        &base,
        child_uuid,
        &writes,
        &[],
    );
    for (index, start) in child.blocks.iter().enumerate() {
        if let Some(start) = start {
            xts_encrypt(
                &dek,
                (index * block / 512) as u64,
                &mut child.bytes[*start..*start + block],
            );
        }
    }
    let store = encode(&key_store(
        "AES-XTS256-PLAIN64",
        "PBKDF2-SHA256",
        32,
        b"secret",
        &dek,
    ));
    let media = [
        VboxMedium {
            uuid: base_uuid,
            location: "VM.vdi".to_owned(),
            parent: None,
            properties: vec![
                ("CRYPT/KeyId".to_owned(), "VM".to_owned()),
                ("CRYPT/KeyStore".to_owned(), store),
            ],
        },
        VboxMedium {
            uuid: child_uuid,
            location: format!("Snapshots/{{{}}}.vdi", uuid_text(&child_uuid)),
            parent: Some(0),
            properties: Vec::new(),
        },
    ];
    let child_name = format!("VM/Snapshots/{{{}}}.vdi", uuid_text(&child_uuid));
    put(
        dir.path(),
        &[
            ("VM/VM.vdi", &base),
            (&child_name, &child.bytes),
            ("VM/VM.vbox", vbox_file(&media).as_bytes()),
        ],
    );
    let path = dir.path().join(&child_name);
    let locked = open_in(dir.path(), &child_name).unwrap();
    let lock = locked
        .lock()
        .expect("locked with its base's key store")
        .clone();
    assert_eq!(lock.name(), "AES-XTS-256");
    assert!(
        lock.facts()
            .iter()
            .any(|fact| fact.label == "Key store" && fact.value == "../VM.vbox")
    );
    assert!(matches!(
        unlock_disk(&locked, &child.bytes, "wrong"),
        Err(UnlockError::WrongPassword)
    ));
    let unlocked = unlock_disk(&locked, &child.bytes, "secret").unwrap();
    let mut chain = resolve(&unlocked, Some(&path), CONTAINERS, &CancelToken::default()).unwrap();
    assert_eq!(chain.len(), 1);
    // The base is locked by the same key store: the child's key opens it.
    let base_lock = chain[0].disk.lock().expect("the base is locked").clone();
    assert_eq!(base_lock.header_digest(), lock.header_digest());
    assert!(ChainKeys::default().unlock(&chain[0].disk).is_none());
    let mut keys = ChainKeys::default();
    keys.remember(&*lock, &unlocked);
    chain[0].disk = keys.unlock(&chain[0].disk).expect("the shared key");
    let flat = assemble(unlocked, chain);
    assert!(read_disk(&flat, &child.bytes) == expected);
    // Debug output names no key.
    assert_eq!(format!("{keys:?}"), "ChainKeys(1 keys)");
}

/// A differencing image that no machine file registers follows its parent:
/// writable over a parent that is (registered without encryption, or plain
/// by its content), read-only over a parent that may be encrypted or is
/// encrypted (its blocks would be encrypted too, with no key here).
#[test]
fn unregistered_snapshots_follow_their_parent() {
    use super::super::CONTAINERS;
    use super::super::parent::{assemble, resolve};
    let disk = mbr_disk().bytes;
    let dek: Vec<u8> = (0..64_u8).map(|byte| byte ^ 0x3C).collect();
    let base_uuid = [0x5A; 16];
    let child_uuid = [0x6B; 16];
    let writes = [(0x1_0000 + 77, vec![0xEE; 5000])];
    let mut plain_base = vdi(&disk, 1 << 20, VDI_NORMAL).bytes;
    plain_base[UUID_AT..UUID_AT + 16].copy_from_slice(&base_uuid);
    let encrypted_base = encrypted_vdi(&disk, 1 << 20, VDI_NORMAL, &dek, &base_uuid);
    let store = encode(&key_store(
        "AES-XTS256-PLAIN64",
        "PBKDF2-SHA256",
        32,
        b"secret",
        &dek,
    ));
    let base_only = |properties: Vec<(String, String)>| {
        vbox_file(&[VboxMedium {
            uuid: base_uuid,
            location: "VM.vdi".to_owned(),
            parent: None,
            properties,
        }])
    };
    let plain_vbox = base_only(Vec::new());
    let encrypted_vbox = base_only(vec![("CRYPT/KeyStore".to_owned(), store)]);
    let chain_of = |base: &[u8], vbox: Option<&str>| {
        let dir = tempfile::tempdir().unwrap();
        let child = vdi_child(
            &disk,
            64 << 10,
            VDI_DIFFERENCING,
            base,
            child_uuid,
            &writes,
            &[],
        );
        put(dir.path(), &[("VM.vdi", base), ("child.vdi", &child.bytes)]);
        if let Some(vbox) = vbox {
            put(dir.path(), &[("VM.vbox", vbox.as_bytes())]);
        }
        let opened = open_in(dir.path(), "child.vdi").unwrap();
        assert!(opened.lock().is_none());
        assert_eq!(
            opened.hidden_encryption(),
            HiddenEncryption::AsParent(MAY_BE_ENCRYPTED_MESSAGE)
        );
        let chain = resolve(
            &opened,
            Some(&dir.path().join("child.vdi")),
            CONTAINERS,
            &CancelToken::default(),
        )
        .unwrap();
        assemble(opened, chain)
    };
    for (label, base, vbox, writable) in [
        ("plain base", &plain_base, None, true),
        ("registered base", &plain_base, Some(&plain_vbox), true),
        ("noise base", &encrypted_base, None, false),
        (
            "encrypted base",
            &encrypted_base,
            Some(&encrypted_vbox),
            false,
        ),
    ] {
        let assembled = chain_of(base, vbox.map(String::as_str));
        assert_eq!(
            matches!(assembled.write_support(), WriteSupport::Writable(_)),
            writable,
            "{label}"
        );
        if !writable {
            assert!(
                matches!(
                    assembled.write_support(),
                    WriteSupport::ReadOnly(MAY_BE_ENCRYPTED_MESSAGE)
                ),
                "{label}"
            );
        }
    }
}

#[test]
fn parent_locations_come_from_the_media_registry() {
    let dir = tempfile::tempdir().unwrap();
    let medium = |byte: u8, location: &str, parent: Option<usize>| VboxMedium {
        uuid: [byte; 16],
        location: location.to_owned(),
        parent,
        properties: Vec::new(),
    };
    let media = [
        medium(1, "VM.vdi", None),
        medium(2, "Snapshots\\{two}.vdi", Some(0)),
        medium(3, "/srv/disks/three.vdi", None),
        medium(4, "C:\\VMs\\four.vdi", None),
        medium(5, "", None),
    ];
    put(
        dir.path(),
        &[
            ("VM/VM.vbox", vbox_file(&media).as_bytes()),
            ("VM/Snapshots/x.vdi", b""),
        ],
    );
    let below = Siblings::of(&dir.path().join("VM/Snapshots/x.vdi")).unwrap();
    let beside = Siblings::of(&dir.path().join("VM/x.vdi")).unwrap();
    let find = |siblings: &Siblings, byte: u8| locations(Some(siblings), &guid_text(&[byte; 16]));
    // Relative to the machine folder, so one level up from Snapshots/.
    assert_eq!(find(&below, 1), ["../VM.vdi"]);
    assert_eq!(find(&beside, 1), ["VM.vdi"]);
    assert_eq!(find(&below, 2), ["../Snapshots\\{two}.vdi"]);
    // Absolute ones as they are (parent.rs decides what to open).
    assert_eq!(find(&below, 3), ["/srv/disks/three.vdi"]);
    assert_eq!(find(&below, 4), ["C:\\VMs\\four.vdi"]);
    assert!(find(&below, 5).is_empty(), "{:?}", find(&below, 5));
    assert!(find(&below, 9).is_empty(), "{:?}", find(&below, 9));
    assert_eq!(locations(None, &guid_text(&[1; 16])), Vec::<String>::new());
    // A machine file next to the image decides, even one that registers the
    // image somewhere else.
    put(
        dir.path(),
        &[(
            "VM/Snapshots/Other.vbox",
            vbox_file(&[medium(1, "elsewhere.vdi", None)]).as_bytes(),
        )],
    );
    assert_eq!(find(&below, 1), ["elsewhere.vdi"]);
}

/// The refusal of a synthetic image whose key store `raw` was edited.
fn refusal_of(raw: &[u8]) -> Refusal {
    let dir = tempfile::tempdir().unwrap();
    let uuid = [0x33; 16];
    put(
        dir.path(),
        &[
            ("disk.vdi", &vdi(&mbr_disk().bytes, 4096, VDI_NORMAL).bytes),
            ("M.vbox", machine_file(&uuid, &encode(raw)).as_bytes()),
        ],
    );
    let mut bytes = std::fs::read(dir.path().join("disk.vdi")).unwrap();
    bytes[UUID_AT..UUID_AT + 16].copy_from_slice(&uuid);
    std::fs::write(dir.path().join("disk.vdi"), &bytes).unwrap();
    match open_in(dir.path(), "disk.vdi") {
        Err(DiskError::Refused(refusal)) => *refusal,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn unsupported_key_stores_are_refused_with_what_they_say() {
    let good = key_store("AES-XTS256-PLAIN64", "PBKDF2-SHA256", 32, b"pass", &[9; 64]);
    let item = |refusal: &Refusal, name: &str| {
        refusal
            .items
            .iter()
            .find(|item| item.name == name)
            .and_then(|item| item.value.clone())
    };
    // Another version.
    let mut raw = good.clone();
    raw[4..6].copy_from_slice(&0x0200_u16.to_le_bytes());
    let refusal = refusal_of(&raw);
    assert_eq!(refusal.category, Category::Encrypted);
    assert_eq!(refusal.message, KEY_STORE_VERSION_MESSAGE);
    assert_eq!(item(&refusal, "u16Version").as_deref(), Some("0x0200"));
    assert!(refusal.facts.iter().any(|fact| fact.label == "Key store"));
    // Another cipher (the test-only XOR, AES-CBC).
    for name in [&b"XOR\0"[..], b"AES-CBC256\0"] {
        let mut raw = good.clone();
        raw[6..38].fill(0);
        raw[6..6 + name.len()].copy_from_slice(name);
        let refusal = refusal_of(&raw);
        assert_eq!(refusal.message, crypt::cipher::UNSUPPORTED_CIPHER);
        assert_eq!(
            item(&refusal, "szCipher").as_deref(),
            Some(std::str::from_utf8(&name[..name.len() - 1]).unwrap())
        );
        let text = std::str::from_utf8(&name[..name.len() - 1]).unwrap();
        assert!(
            refusal
                .facts
                .iter()
                .any(|fact| fact.label == "Cipher" && fact.value == text)
        );
    }
    // Another key derivation.
    let mut raw = good.clone();
    raw[38..70].fill(0);
    raw[38..51].copy_from_slice(b"PBKDF2-SHA512");
    let refusal = refusal_of(&raw);
    assert_eq!(refusal.message, crypt::kdf::UNSUPPORTED_KDF);
    assert_eq!(
        item(&refusal, "szKeyDeriv").as_deref(),
        Some("PBKDF2-SHA512")
    );
    // Impossible sizes.
    for (at, value, name) in [
        (70, 48_u32, "cbKey"),
        (106, 0, "cbDekDigest"),
        (106, 33, "cbDekDigest"),
        (182, 32, "cbDekEnc"),
        (182, 65, "cbDekEnc"),
    ] {
        let mut raw = good.clone();
        raw[at..at + 4].copy_from_slice(&value.to_le_bytes());
        let refusal = refusal_of(&raw);
        assert_eq!(refusal.message, KEY_STORE_MESSAGE, "{name}");
        assert_eq!(item(&refusal, name), Some(value.to_string()));
    }
    // Too many rounds, or none.
    for (at, rounds) in [(178, u32::MAX), (142, u32::MAX), (178, 0)] {
        let mut raw = good.clone();
        raw[at..at + 4].copy_from_slice(&rounds.to_le_bytes());
        let refusal = refusal_of(&raw);
        assert_eq!(refusal.category, Category::Encrypted);
        assert!(refusal.facts.iter().any(|fact| fact.label == "Key store"));
    }
    // Not 250 bytes.
    let refusal = refusal_of(&good[..249]);
    assert_eq!(refusal.message, KEY_STORE_MESSAGE);
}

#[test]
fn machine_files_are_read_with_care() {
    let text = machine_file(&[1; 16], "QUJD&#13;&#10;REVG");
    let disks = parse_machine_file(&text).unwrap();
    assert_eq!(disks.len(), 1);
    assert_eq!(
        disks[0].properties,
        [
            ("CRYPT/KeyId".to_owned(), "M & M".to_owned()),
            ("CRYPT/KeyStore".to_owned(), "QUJD\r\nREVG".to_owned()),
        ]
    );
    // A differencing image uses its base's key store.
    let nested = r#"<HardDisks>
        <HardDisk uuid="{AAAAAAAA-0000-0000-0000-000000000001}">
          <Property name="CRYPT/KeyStore" value="base"/>
          <HardDisk uuid="{aaaaaaaa-0000-0000-0000-000000000002}">
            <HardDisk uuid="{aaaaaaaa-0000-0000-0000-000000000003}"/>
          </HardDisk>
        </HardDisk>
        <HardDisk uuid="{aaaaaaaa-0000-0000-0000-000000000004}"/>
      </HardDisks>"#;
    let disks = parse_machine_file(nested).unwrap();
    assert_eq!(disks.len(), 4);
    for (uuid, base) in [
        ("aaaaaaaa-0000-0000-0000-000000000001", Some("base")),
        ("AAAAAAAA-0000-0000-0000-000000000003", Some("base")),
        ("aaaaaaaa-0000-0000-0000-000000000004", None),
    ] {
        let disk = registered(&disks, uuid).unwrap();
        assert_eq!(
            disk.properties.first().map(|(_, value)| value.as_str()),
            base,
            "{uuid}"
        );
    }
    assert!(registered(&disks, "bbbbbbbb-0000-0000-0000-000000000001").is_none());
    // Character references.
    assert_eq!(
        decode_entities("a&#65;&#x42;&lt;&gt;&quot;&apos;&amp;").as_deref(),
        Some("aAB<>\"'&")
    );
    for broken in [
        "&",
        "&nbsp;",
        "&#xZZ;",
        "&#1114112;",
        "&#;",
        "&verylongentity;",
    ] {
        assert!(decode_entities(broken).is_none(), "{broken}");
    }
    // Not well-formed: nothing from it.
    for broken in [
        "<a><b></a></b>",
        "<a>",
        "<a",
        "</a>",
        "<!-- open",
        "<a b=\"1></a>",
        "<a b=1></a>",
        r#"<!DOCTYPE x [<!ENTITY e "x">]><a/>"#,
        r#"<HardDisk uuid="&e;"/>"#,
    ] {
        assert!(parse_machine_file(broken).is_none(), "{broken}");
    }
    // Bounded depth.
    let deep = "<a>".repeat(MAX_DEPTH + 1) + "</a>".repeat(MAX_DEPTH + 1).as_str();
    assert!(parse_machine_file(&deep).is_none());
    let deep = "<a>".repeat(MAX_DEPTH) + "</a>".repeat(MAX_DEPTH).as_str();
    assert!(parse_machine_file(&deep).is_some());
}

#[test]
fn only_a_few_small_regular_files_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let siblings = Siblings::of(&dir.path().join("disk.vdi")).unwrap();
    let mut names: Vec<String> = (0..12).map(|index| format!("m{index:02}.VBOX")).collect();
    names.push("x.vbox-prev".to_owned());
    names.push("notes.txt".to_owned());
    for name in &names {
        std::fs::write(dir.path().join(name), b"<a/>").unwrap();
    }
    std::fs::create_dir(dir.path().join("folder.vbox")).unwrap();
    let found = siblings
        .names_ending_with(".vbox", MAX_MACHINE_FILES)
        .unwrap();
    assert_eq!(found.len(), MAX_MACHINE_FILES);
    assert_eq!(found[0], "folder.vbox");
    assert_eq!(found[1], "m00.VBOX");
    assert_eq!(siblings.read_small("folder.vbox", 100).unwrap(), None);
    assert_eq!(siblings.read_small("m00.VBOX", 3).unwrap(), None);
    assert_eq!(
        siblings.read_small("m00.VBOX", 4).unwrap().as_deref(),
        Some(&b"<a/>"[..])
    );
    assert_eq!(siblings.read_small("../m00.VBOX", 4).unwrap(), None);
    let parent = siblings.parent().unwrap();
    assert_eq!(
        parent.names_ending_with(".vbox", 8).unwrap(),
        Vec::<String>::new()
    );
    #[cfg(unix)]
    {
        // A FIFO is never opened (that would block).
        let fifo = dir.path().join("pipe.vbox");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status();
        if status.is_ok_and(|status| status.success()) {
            assert_eq!(siblings.read_small("pipe.vbox", 100).unwrap(), None);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Random text never panics the machine file reader.
    #[test]
    fn random_machine_files_never_panic(text in "[<>/!?\\[\\]\"'=&#;a-zA-Z0-9 :{}-]{0,200}") {
        let _ = parse_machine_file(&text);
    }

    /// Edited machine files never panic, nor do they hang.
    #[test]
    fn edited_machine_files_never_panic(at in 0usize..4096, byte in any::<u8>(), cut in 0usize..4096) {
        let original = String::from_utf8(test_fixtures::vdisk(VBOX)).unwrap();
        let mut bytes = original.into_bytes();
        if at < bytes.len() {
            bytes[at] = byte;
        }
        bytes.truncate(cut.max(1) + bytes.len() / 2);
        if let Ok(text) = std::str::from_utf8(&bytes) {
            let _ = parse_machine_file(text);
        }
    }

    /// Edited registries of snapshots never panic: the parent locations
    /// found are few, short and free of NUL.
    #[test]
    fn edited_media_registries_never_panic(
        edits in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..12),
        cut in any::<prop::sample::Index>(),
    ) {
        let parent = [0x12; 16];
        let child = [0x34; 16];
        let media = [
            VboxMedium {
                uuid: parent,
                location: "../Disks/base disk.vdi".to_owned(),
                ..VboxMedium::default()
            },
            VboxMedium {
                uuid: child,
                location: "Snapshots/child.vdi".to_owned(),
                parent: Some(0),
                properties: vec![("CRYPT/KeyId".to_owned(), "vm".to_owned())],
            },
        ];
        let mut bytes = vbox_file(&media).into_bytes();
        for (at, byte) in edits {
            let at = at.index(bytes.len());
            bytes[at] = byte;
        }
        bytes.truncate(cut.index(bytes.len()) + 1);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("VM.vbox"), &bytes).unwrap();
        let siblings = Siblings::of(&dir.path().join("x.vdi")).unwrap();
        let found = locations(Some(&siblings), &guid_text(&parent));
        prop_assert!(found.len() <= MAX_LOCATIONS);
        for location in found {
            prop_assert!(location.len() <= MAX_LOCATION + 3);
            prop_assert!(!location.contains('\0'));
        }
        let _ = lock(Some(&siblings), &[0; 512]);
    }

    /// Random and edited key stores never panic: refused or locked.
    #[test]
    fn hostile_key_stores_never_panic(
        flips in proptest::collection::vec((0usize..KEY_STORE_BYTES, any::<u8>()), 0..8),
        random in proptest::collection::vec(any::<u8>(), 0..300),
        use_random in any::<bool>(),
    ) {
        let mut raw = key_store("AES-XTS256-PLAIN64", "PBKDF2-SHA256", 32, b"pass", &[9; 64]);
        for (at, byte) in flips {
            raw[at] = byte;
        }
        // Keep the rounds low so that the property stays quick.
        for at in [142, 178] {
            if le32(&raw, at) > 1000 {
                raw[at..at + 4].copy_from_slice(&50_u32.to_le_bytes());
            }
        }
        let raw = if use_random { random } else { raw };
        let facts = raw_facts(&raw);
        if raw.len() == KEY_STORE_BYTES
            && let Ok(store) = KeyStore::parse(&raw, &facts)
        {
            let _ = store.unlock(b"pass", &CancelToken::default());
        }
        let _ = decode_key_store(&encode(&raw).replace("&#10;", "\n"));
    }
}
