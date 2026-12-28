//! Tests of the EFS keys: the key blobs, the ciphers of the 512-byte blocks
//! (DESX against ntfs-3g's own vector), the unwrapping of a file key with a
//! certificate and the keyring. The decryption of whole files, checked
//! against ntfs-3g's `ntfsdecrypt`, is tested with the volume
//! (`ntfs_efs_tests.rs`).
#![allow(clippy::cast_possible_truncation)]

use proptest::prelude::*;
use rsa::traits::PublicKeyParts;

use super::*;
use crate::archive::vdisk::test_fixtures as fixtures;
use crate::vfs::CancelToken;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// A key blob for `algorithm` with the key `key`.
fn blob(algorithm: u32, key: &[u8]) -> Vec<u8> {
    let len = u32::try_from(key.len()).unwrap();
    let mut blob = Vec::new();
    blob.extend_from_slice(&len.to_le_bytes());
    blob.extend_from_slice(&(len * 8).to_le_bytes());
    blob.extend_from_slice(&algorithm.to_le_bytes());
    blob.extend_from_slice(&[0; 4]);
    blob.extend_from_slice(key);
    blob
}

/// ntfs-3g's check of its DESX key expansion (`ntfs_desx_key_expand_test`).
#[test]
fn desx_keys_match_ntfs_3g() {
    let (des, before, after) = desx_keys(&hex("a1f9e0b253239e8f0f9145d98e20ec30"));
    assert_eq!(&des[..], hex("27d19309cb78931f"));
    assert_eq!(&before[..], hex("edda4c476049db8d"));
    assert_eq!(&after[..], hex("75f6a01ac0ca281e"));
}

#[test]
fn key_blobs_name_their_algorithm() {
    for (algorithm, len, name) in [
        (CALG_AES_256, 32_u8, "AES-256"),
        (CALG_3DES, 24, "3DES"),
        (CALG_DESX, 16, "DESX"),
    ] {
        let key: Vec<u8> = (0..len).map(|byte| byte * 7 + 1).collect();
        assert_eq!(
            Fek::parse(&blob(algorithm, &key)).unwrap().algorithm(),
            name
        );
        // Longer blobs are read (as ntfsdecrypt does); shorter ones not.
        let mut longer = blob(algorithm, &key);
        longer.extend_from_slice(&[0; 9]);
        assert!(Fek::parse(&longer).is_ok());
        let short = blob(algorithm, &key);
        assert_eq!(
            Fek::parse(&short[..short.len() - 1]).unwrap_err(),
            FekError::Damaged
        );
        // A key length that is not the algorithm's.
        let wrong = blob(algorithm, &key[..key.len() - 1]);
        assert_eq!(Fek::parse(&wrong).unwrap_err(), FekError::Damaged);
    }
    // DES (0x6601) and unknown ids are named; empty blobs are damage.
    assert_eq!(
        Fek::parse(&blob(0x6601, &[1; 8])).unwrap_err(),
        FekError::Unsupported(0x6601)
    );
    assert_eq!(
        Fek::parse(&blob(0x1234, &[1; 8])).unwrap_err(),
        FekError::Damaged
    );
    assert_eq!(Fek::parse(&[]).unwrap_err(), FekError::Damaged);
    assert!(unsupported_algorithm(0x6601).contains("0x6601"));
}

#[test]
fn blocks_round_trip_and_depend_on_their_offset() {
    for (algorithm, len) in [(CALG_AES_256, 32_u8), (CALG_3DES, 24), (CALG_DESX, 16)] {
        let key: Vec<u8> = (0..len).map(|byte| byte ^ 0x5A).collect();
        let fek = Fek::parse(&blob(algorithm, &key)).unwrap();
        let plain: [u8; EFS_BLOCK] = std::array::from_fn(|at| (at % 251) as u8);
        let mut first = plain;
        fek.encrypt_block(0, &mut first);
        let mut second = plain;
        fek.encrypt_block(512, &mut second);
        assert_ne!(first, plain);
        assert_ne!(first, second, "the IV follows the offset");
        fek.decrypt_block(0, &mut first);
        fek.decrypt_block(512, &mut second);
        assert_eq!(first, plain);
        assert_eq!(second, plain);
    }
}

/// The IVs of the blocks: the constants of ntfsdecrypt plus the offset.
#[test]
fn ivs_follow_the_offset() {
    let key: Vec<u8> = (0..32).collect();
    let fek = Fek::parse(&blob(CALG_AES_256, &key)).unwrap();
    let iv = fek.iv(0x200);
    assert_eq!(iv[..8], 0x5816_657B_E916_1512_u64.to_le_bytes());
    assert_eq!(iv[8..], 0x1989_ADBE_4491_8B61_u64.to_le_bytes());
    let des = Fek::parse(&blob(CALG_3DES, &[3; 24])).unwrap();
    assert_eq!(des.iv(0x400)[..8], 0x1691_1962_9891_B113_u64.to_le_bytes());
}

/// The fixture's user certificate.
fn user() -> Certificate {
    load_pkcs12(
        &fixtures::vdisk("efs-user.pfx"),
        "Zażółć user",
        &CancelToken::default(),
    )
    .unwrap()
    .remove(0)
}

/// A deterministic random source for the padding of the tests.
struct TestRng(u64);

impl rsa::rand_core::TryRng for TestRng {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok((self.try_next_u64()? >> 32) as u32)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        Ok(self.0 ^ (self.0 >> 29))
    }

    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), Self::Error> {
        for byte in out {
            *byte = (self.try_next_u64()? >> 40) as u8;
        }
        Ok(())
    }
}

impl rsa::rand_core::TryCryptoRng for TestRng {}

/// `blob` encrypted for `certificate` as EFS stores it (PKCS #1 v1.5,
/// byte-reversed).
fn wrap(certificate: &Certificate, blob: &[u8]) -> Vec<u8> {
    let public = certificate.key.to_public_key();
    let mut wrapped = public
        .encrypt(&mut TestRng(7), rsa::Pkcs1v15Encrypt, blob)
        .unwrap();
    wrapped.reverse();
    wrapped
}

#[test]
fn certificates_unwrap_file_keys() {
    let user = user();
    let wrapped = wrap(&user, &blob(CALG_AES_256, &[9; 32]));
    assert_eq!(wrapped.len(), user.key.size());
    assert_eq!(user.decrypt_key(&wrapped).unwrap().algorithm(), "AES-256");
    // Damaged: another length, other bytes.
    assert_eq!(
        user.decrypt_key(&wrapped[1..]).unwrap_err(),
        FekError::Damaged
    );
    let mut damaged = wrapped.clone();
    damaged[7] ^= 1;
    assert_eq!(user.decrypt_key(&damaged).unwrap_err(), FekError::Damaged);
    // An algorithm lcmd does not decrypt.
    let wrapped = wrap(&user, &blob(0x6601, &[1; 8]));
    assert_eq!(
        user.decrypt_key(&wrapped).unwrap_err(),
        FekError::Unsupported(0x6601)
    );
}

#[test]
fn the_keyring_finds_by_thumbprint_and_is_bounded() {
    let certificates = Certificates::default();
    assert!(certificates.is_empty());
    certificates.add(vec![user()]);
    certificates.add(vec![user()]);
    assert_eq!(certificates.len(), 1, "one per thumbprint");
    let thumbprint = *user().thumbprint();
    assert!(certificates.find(&thumbprint).is_some());
    assert!(certificates.find(&[0; 20]).is_none());
    let key = user().key;
    let many = (0..=MAX_CERTIFICATES)
        .map(|index| Certificate::new(key.clone(), [u8::try_from(index).unwrap(); 20], None))
        .collect();
    certificates.add(many);
    assert_eq!(certificates.len(), MAX_CERTIFICATES);
    // The oldest went first.
    assert!(certificates.find(&thumbprint).is_none());
    assert!(certificates.find(&[0; 20]).is_none());
    assert!(certificates.find(&[1; 20]).is_some());
    certificates.clear();
    assert!(certificates.is_empty());
    // The debug output shows no key.
    let debug = format!("{:?}", user());
    assert!(
        debug.contains("lcmd user") && !debug.contains("PrivateKey"),
        "{debug}"
    );
}

proptest! {
    /// Any 512-byte block decrypts back to what was encrypted, at any
    /// offset, with any key.
    #[test]
    fn any_block_round_trips(
        algorithm in prop::sample::select(vec![CALG_AES_256, CALG_3DES, CALG_DESX]),
        key in proptest::collection::vec(any::<u8>(), 32),
        offset in (0_u64..1 << 40).prop_map(|block| block * 512),
        data in proptest::collection::vec(any::<u8>(), EFS_BLOCK),
    ) {
        let len = match algorithm {
            CALG_AES_256 => 32,
            CALG_3DES => 24,
            _ => 16,
        };
        let fek = Fek::parse(&blob(algorithm, &key[..len])).unwrap();
        let plain: [u8; EFS_BLOCK] = data.try_into().unwrap();
        let mut block = plain;
        fek.encrypt_block(offset, &mut block);
        fek.decrypt_block(offset, &mut block);
        prop_assert_eq!(block, plain);
    }

    /// Any bytes as a key blob: a key or a refusal, never a panic.
    #[test]
    fn any_blob_parses_or_is_refused(blob in proptest::collection::vec(any::<u8>(), 0..64)) {
        let _ = Fek::parse(&blob);
    }
}
