//! Unit tests of the fscrypt primitives (known answers, round trips) and
//! regression tests for malformed contexts, policies and `fscrypt` tool
//! metadata. The whole flow over a real image is in `ext/fscrypt_tests.rs`
//! and `tests/vdisk_fscrypt.rs`.

use super::protector::{self, FscryptLock, MAX_WRAPPED_KEYS, PolicyData, Protector};
use super::*;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

// ---- protocol buffers, written as the tool writes them ----

fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = u8::try_from(value & 0x7F).unwrap();
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn field_varint(number: u64, value: u64, out: &mut Vec<u8>) {
    varint(number << 3, out);
    varint(value, out);
}

fn field_bytes(number: u64, value: &[u8], out: &mut Vec<u8>) {
    varint((number << 3) | 2, out);
    varint(value.len() as u64, out);
    out.extend_from_slice(value);
}

/// A `WrappedKeyData` of `key` wrapped with `wrapping` (as the tool wraps).
fn wrap(wrapping: &[u8; 32], key: &[u8]) -> Vec<u8> {
    let mut stretched = [0; 64];
    hkdf_sha256(wrapping, &mut stretched);
    let iv = [7; 16];
    let mut encrypted = key.to_vec();
    protector::aes_ctr(&stretched[..32], &iv, &mut encrypted).unwrap();
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(&stretched[32..]).unwrap();
    mac.update(&iv);
    mac.update(&encrypted);
    let hmac = mac.finalize().into_bytes();
    let mut out = Vec::new();
    field_bytes(1, &iv, &mut out);
    field_bytes(2, &encrypted, &mut out);
    field_bytes(3, &hmac, &mut out);
    out
}

fn costs(time: u64, memory: u64, parallelism: u64) -> Vec<u8> {
    let mut out = Vec::new();
    field_varint(2, time, &mut out);
    field_varint(3, memory, &mut out);
    field_varint(4, parallelism, &mut out);
    out
}

fn protector_data(source: u64, costs: &[u8], salt: &[u8], wrapped: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    field_bytes(1, b"0123456789abcdef", &mut out);
    field_varint(2, source, &mut out);
    field_bytes(3, b"name", &mut out);
    if !costs.is_empty() {
        field_bytes(4, costs, &mut out);
    }
    if !salt.is_empty() {
        field_bytes(5, salt, &mut out);
    }
    if !wrapped.is_empty() {
        field_bytes(7, wrapped, &mut out);
    }
    out
}

fn policy_data(descriptor: &str, wrapped: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    field_bytes(1, descriptor.as_bytes(), &mut out);
    for key in wrapped {
        let mut inner = Vec::new();
        field_bytes(1, b"0123456789abcdef", &mut inner);
        field_bytes(2, key, &mut inner);
        field_bytes(3, &inner, &mut out);
    }
    out
}

fn v2_policy(flags: u8) -> Policy {
    Policy {
        contents: MODE_AES_256_XTS,
        filenames: MODE_AES_256_CTS,
        flags,
        log2_data_unit: 0,
        key: KeyRef::Identifier([0x11; 16]),
    }
}

/// A v2 policy with `flags` whose key is `master`.
fn keyed_policy(master: &[u8], flags: u8) -> Policy {
    let mut identifier = [0; 16];
    hkdf_expand(
        &hkdf_extract(master),
        HKDF_KEY_IDENTIFIER,
        &[],
        &mut identifier,
    );
    Policy {
        key: KeyRef::Identifier(identifier),
        ..v2_policy(flags)
    }
}

fn is_damaged(error: &DiskError) -> bool {
    matches!(error, DiskError::Invalid(_))
}

// ---- known answers ----

#[test]
fn siphash_matches_the_reference_vector() {
    let key: [u8; 16] = std::array::from_fn(|index| u8::try_from(index).unwrap());
    // SipHash-2-4 of the bytes 00..07 with the key 00..0f: 93f5f5799a932462.
    let value = u64::from_le_bytes(std::array::from_fn(|index| u8::try_from(index).unwrap()));
    assert_eq!(siphash(&key, value), 0x93f5_f579_9a93_2462);
}

#[test]
fn hkdf_sha256_matches_rfc_5869_without_salt_and_info() {
    // RFC 5869, test case 3.
    let mut out = [0; 42];
    hkdf_sha256(&[0x0b; 22], &mut out);
    assert_eq!(
        out.to_vec(),
        hex(concat!(
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d",
            "9d201395faa4b61a96c8"
        ))
    );
}

#[test]
fn v1_descriptors_are_the_first_bytes_of_a_double_sha512() {
    let key = [0x42; 64];
    let expected = Sha512::digest(Sha512::digest(key));
    assert_eq!(v1_descriptor(&key)[..], expected[..8]);
}

/// AES-256-CBC-CS3 encryption (the kernel's `cts(cbc(aes))`), for the round
/// trip.
fn cts_encrypt(aes: &Aes256, iv: [u8; 16], plain: &[u8]) -> Vec<u8> {
    let count = plain.len().div_ceil(16);
    let mut padded = plain.to_vec();
    padded.resize(count * 16, 0);
    let mut previous = iv;
    let mut blocks = Vec::new();
    for chunk in padded.chunks(16) {
        let mut block = Array::<u8, U16>::default();
        for (out, (a, b)) in block.iter_mut().zip(chunk.iter().zip(previous)) {
            *out = a ^ b;
        }
        aes.encrypt_block(&mut block);
        previous.copy_from_slice(&block);
        blocks.push(block.to_vec());
    }
    if count > 1 {
        let tail = plain.len() - 16 * (count - 1);
        blocks.swap(count - 2, count - 1);
        blocks[count - 1].truncate(tail);
    }
    blocks.concat()
}

#[test]
fn cts_decrypts_what_cs3_encrypts_for_every_length() {
    let aes = Aes256::new_from_slice(&[0x5a; 32]).unwrap();
    let iv = [3; 16];
    for len in 16..=80_usize {
        let plain: Vec<u8> = (0..len)
            .map(|index| u8::try_from((index * 13 + 1) % 256).unwrap())
            .collect();
        let mut data = cts_encrypt(&aes, iv, &plain);
        assert_eq!(data.len(), len);
        cts_decrypt(&aes, Array::from(iv), &mut data);
        assert_eq!(data, plain, "length {len}");
    }
}

#[test]
fn short_names_and_partial_blocks_are_damaged() {
    let master = [0x24; 64];
    let key = FolderKey::new(keyed_policy(&master, 0x02), &master).unwrap();
    let names = key.cipher(Use::Names, &[9; 16], 12, &[0; 16]).unwrap();
    // A short or empty name is damaged, never a panic.
    for len in [0, 1, 15] {
        assert!(is_damaged(&names.decrypt_name(&vec![0; len]).unwrap_err()));
    }
    // Every name of 16 bytes or more decrypts to something.
    for len in [16, 17, 31, 32, 255] {
        assert!(names.decrypt_name(&vec![0xAB; len]).is_ok());
    }
    // Contents need whole AES blocks.
    let contents = key.cipher(Use::Contents, &[9; 16], 12, &[0; 16]).unwrap();
    for len in [0, 8, 17] {
        assert!(is_damaged(
            &contents.decrypt_unit(0, &mut vec![0; len]).unwrap_err()
        ));
    }
    // The cipher of one use refuses the other.
    assert!(names.decrypt_unit(0, &mut [0; 16]).is_err());
    assert!(contents.decrypt_name(&[0; 16]).is_err());
}

#[test]
fn inode_based_ivs_refuse_block_numbers_past_32_bits() {
    let master = [0x24; 64];
    for flags in [FLAG_IV_INO_LBLK_64, FLAG_IV_INO_LBLK_32] {
        let key = FolderKey::new(keyed_policy(&master, flags), &master).unwrap();
        let cipher = key.cipher(Use::Contents, &[0; 16], 12, &[1; 16]).unwrap();
        assert!(
            cipher
                .decrypt_unit(u64::from(u32::MAX), &mut [0; 32])
                .is_ok()
        );
        assert!(is_damaged(
            &cipher.decrypt_unit(1 << 32, &mut [0; 32]).unwrap_err()
        ));
    }
}

#[test]
fn no_key_names_hash_the_end_of_long_names() {
    let short = nokey_name(0x0403_0201, 0x0807_0605, &[1; 32]);
    let raw = URL_SAFE_NO_PAD.decode(&short).unwrap();
    assert_eq!(raw.len(), 8 + 32);
    // The folder hash first, as the kernel's struct (little-endian words).
    assert_eq!(raw[..8], [1, 2, 3, 4, 5, 6, 7, 8]);
    let long = nokey_name(0, 0, &[1; 255]);
    assert_eq!(URL_SAFE_NO_PAD.decode(&long).unwrap().len(), 8 + 149 + 32);
    // No-key names are names: no separators.
    assert!(!long.contains('/') && !long.contains('\0'));
}

// ---- contexts and policies ----

fn v2_context() -> Vec<u8> {
    let mut value = vec![2, MODE_AES_256_XTS, MODE_AES_256_CTS, 0x02, 0, 0, 0, 0];
    value.extend_from_slice(&[0x11; 16]);
    value.extend_from_slice(&[0x22; 16]);
    value
}

#[test]
fn contexts_parse_both_versions() {
    let v2 = Context::parse(&v2_context()).unwrap();
    assert_eq!(v2.policy, v2_policy(0x02));
    assert_eq!(v2.nonce, [0x22; 16]);
    let mut v1 = vec![1, MODE_AES_256_XTS, MODE_AES_256_CTS, 0x03];
    v1.extend_from_slice(&[0x33; 8]);
    v1.extend_from_slice(&[0x44; 16]);
    assert_eq!(v1.len(), CONTEXT_V1_LEN);
    let v1 = Context::parse(&v1).unwrap();
    assert_eq!(v1.policy.key, KeyRef::Descriptor([0x33; 8]));
    assert_eq!((v1.policy.version(), v1.policy.padding()), (1, 32));
    v1.policy.check().unwrap();
}

#[test]
fn malformed_contexts_are_damaged() {
    let good = v2_context();
    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0],
        vec![3; 40],
        good[..39].to_vec(),
        [good.clone(), vec![0]].concat(),
    ];
    // The v1 length with the v2 version and the other way round.
    let mut value = good[..28].to_vec();
    value[0] = 2;
    cases.push(value);
    let mut value = good.clone();
    value[0] = 1;
    cases.push(value);
    // Reserved bytes must be zero.
    for at in 5..8 {
        let mut value = good.clone();
        value[at] = 1;
        cases.push(value);
    }
    for case in cases {
        assert!(is_damaged(&Context::parse(&case).unwrap_err()), "{case:?}");
    }
}

#[test]
fn malformed_policies_are_damaged() {
    let damaged = [
        // Unknown flags, and two IV flags at once.
        v2_policy(0x20),
        v2_policy(FLAG_IV_INO_LBLK_64 | FLAG_IV_INO_LBLK_32),
        v2_policy(FLAG_DIRECT_KEY | FLAG_IV_INO_LBLK_64),
        // DIRECT_KEY needs Adiantum.
        v2_policy(FLAG_DIRECT_KEY),
        // Bad data unit sizes.
        Policy {
            log2_data_unit: 8,
            ..v2_policy(0)
        },
        Policy {
            log2_data_unit: 17,
            ..v2_policy(0)
        },
        // Mismatched or unknown modes.
        Policy {
            filenames: MODE_AES_256_XTS,
            ..v2_policy(0)
        },
        Policy {
            contents: 0,
            filenames: 0,
            ..v2_policy(0)
        },
        Policy {
            contents: 200,
            ..v2_policy(0)
        },
        // v1 has no inode-based IVs.
        Policy {
            key: KeyRef::Descriptor([0; 8]),
            ..v2_policy(FLAG_IV_INO_LBLK_64)
        },
        // HCTR2 is v2 only.
        Policy {
            filenames: MODE_AES_256_HCTR2,
            key: KeyRef::Descriptor([0; 8]),
            ..v2_policy(0)
        },
    ];
    for policy in damaged {
        assert!(is_damaged(&policy.check().unwrap_err()), "{policy:?}");
    }
}

#[test]
fn other_modes_are_refused_naming_them() {
    for (contents, filenames, flags, named) in [
        (MODE_ADIANTUM, MODE_ADIANTUM, FLAG_DIRECT_KEY, "Adiantum"),
        (MODE_ADIANTUM, MODE_ADIANTUM, 0, "Adiantum"),
        (MODE_AES_256_XTS, MODE_AES_256_HCTR2, 0, "HCTR2"),
        (MODE_AES_128_CBC, MODE_AES_128_CTS, 0, "AES-128"),
        (MODE_SM4_XTS, MODE_SM4_CTS, 0, "SM4"),
    ] {
        let policy = Policy {
            contents,
            filenames,
            ..v2_policy(flags)
        };
        match policy.check().unwrap_err() {
            DiskError::Refused(refusal) => {
                assert_eq!(refusal.category, Category::Encrypted);
                assert!(refusal.message.contains(named), "{}", refusal.message);
            }
            other => panic!("{policy:?}: {other:?}"),
        }
        // A key for it is refused the same way.
        assert!(matches!(
            FolderKey::new(policy, &[0; 64]),
            Err(DiskError::Refused(_))
        ));
    }
}

#[test]
fn keys_are_checked_against_the_policy() {
    let master = [0x24; 64];
    let v2 = keyed_policy(&master, 0x02);
    assert!(FolderKey::new(v2, &master).is_ok());
    let refused = |result: Result<FolderKey, DiskError>| match result {
        Err(DiskError::Refused(refusal)) => refusal.message,
        other => panic!("{other:?}"),
    };
    // Another key, and keys of a hardware-wrapped size.
    assert!(refused(FolderKey::new(v2, &[0x25; 64])).contains("does not match"));
    assert!(refused(FolderKey::new(v2, &[0; 100])).contains("hardware"));
    assert!(refused(FolderKey::new(v2, &[0; 8])).contains("hardware"));
    // v1: the descriptor, and AES-256-XTS needs 64 bytes.
    let v1 = Policy {
        key: KeyRef::Descriptor(v1_descriptor(&master)),
        ..v2_policy(0x02)
    };
    assert!(FolderKey::new(v1, &master).is_ok());
    let short = [0x24; 32];
    let v1_short = Policy {
        key: KeyRef::Descriptor(v1_descriptor(&short)),
        ..v1
    };
    assert!(matches!(
        FolderKey::new(v1_short, &short),
        Err(DiskError::Refused(_))
    ));
    // The key's debug output shows no key material.
    let shown = format!("{:?}", FolderKey::new(v2, &master).unwrap());
    assert!(!shown.contains("36, 36, 36"), "{shown}");
}

// ---- the fscrypt tool's metadata ----

#[test]
fn wrapped_keys_unwrap_with_their_key_only() {
    let wrapping = [0x5c; 32];
    let data = policy_data("1111111111111111", &[&wrap(&wrapping, &[0xEE; 64])]);
    let parsed = PolicyData::parse(&data).unwrap();
    assert_eq!(
        parsed.protectors().collect::<Vec<_>>(),
        ["0123456789abcdef"]
    );
    let (_, key) = &parsed.wrapped[0];
    assert_eq!(&key.unwrap_with(&wrapping).unwrap()[..], &[0xEE; 64][..]);
    assert!(key.unwrap_with(&[0x5d; 32]).is_none());
    assert!(key.unwrap_with(&[0x5c; 31]).is_none());
}

#[test]
fn malformed_protobufs_are_damaged() {
    let wrapped = wrap(&[1; 32], &[2; 32]);
    let good = protector_data(2, &costs(1, 64, 1), &[0; 16], &wrapped);
    assert!(Protector::parse(&good).unwrap().takes_passphrase());
    let mut cases: Vec<Vec<u8>> = Vec::new();
    // Truncations that cut a field.
    for len in [1, 2, 5, 19, good.len() - 1] {
        cases.push(good[..len].to_vec());
    }
    cases.extend([
        // Field number 0, groups and unknown wire types.
        vec![0x00, 0x01],
        vec![0x0B],
        vec![0x0C],
        vec![0x0E],
        vec![0x0F],
        // A varint of 11 bytes and one past 64 bits.
        [vec![0x08], vec![0xFF; 10], vec![0x01]].concat(),
        [vec![0x08], vec![0xFF; 9], vec![0x02]].concat(),
        // A length past the end, and a huge one.
        vec![0x0A, 0x05, b'a'],
        [vec![0x0A], vec![0xFF; 9], vec![0x01]].concat(),
        // Fixed fields past the end.
        vec![0x09, 0, 0, 0],
        vec![0x0D, 0],
    ]);
    // Wrong wire types for known fields.
    let mut value = Vec::new();
    field_varint(1, 5, &mut value);
    cases.push([value, good.clone()].concat());
    let mut value = good.clone();
    field_bytes(2, b"custom", &mut value);
    cases.push(value);
    for case in &cases {
        assert!(Protector::parse(case).is_err(), "{case:?}");
        assert!(PolicyData::parse(case).is_err(), "{case:?}");
    }
    // Every truncation fails or parses: never a panic.
    for len in 0..good.len() {
        let _ = Protector::parse(&good[..len]);
        let _ = PolicyData::parse(&good[..len]);
    }
    // Too large.
    let huge = vec![0; protector::MAX_METADATA + 1];
    assert!(Protector::parse(&huge).is_err());
    assert!(PolicyData::parse(&huge).is_err());
    // Unknown fields of every wire type are skipped.
    let mut extended = good.clone();
    field_varint(99, 1, &mut extended);
    varint((100 << 3) | 1, &mut extended);
    extended.extend_from_slice(&[0; 8]);
    varint((102 << 3) | 5, &mut extended);
    extended.extend_from_slice(&[0; 4]);
    field_bytes(101, b"later", &mut extended);
    assert!(Protector::parse(&extended).is_ok());
}

#[test]
fn malformed_protectors_are_damaged() {
    let wrapped = wrap(&[1; 32], &[2; 32]);
    let bad_wrapped = |iv: usize, key: usize, hmac: usize| {
        let mut out = Vec::new();
        field_bytes(1, &vec![0; iv], &mut out);
        field_bytes(2, &vec![0; key], &mut out);
        field_bytes(3, &vec![0; hmac], &mut out);
        out
    };
    let costs = costs(1, 64, 1);
    let cases = [
        // Zero costs, no lanes (256 truncates to 0), out-of-range costs.
        protector_data(2, &self::costs(0, 64, 1), &[0; 16], &wrapped),
        protector_data(2, &self::costs(1, 64, 0), &[0; 16], &wrapped),
        protector_data(2, &self::costs(1, 64, 256), &[0; 16], &wrapped),
        protector_data(2, &self::costs(1 << 33, 64, 1), &[0; 16], &wrapped),
        protector_data(2, &self::costs(1, 1 << 33, 1), &[0; 16], &wrapped),
        // A short or huge salt.
        protector_data(1, &costs, &[0; 4], &wrapped),
        protector_data(2, &costs, &[0; 2000], &wrapped),
        // A passphrase protector without costs.
        protector_data(2, &[], &[0; 16], &wrapped),
        // Wrapped keys with bad sizes.
        protector_data(2, &costs, &[0; 16], &bad_wrapped(15, 32, 32)),
        protector_data(2, &costs, &[0; 16], &bad_wrapped(16, 0, 32)),
        protector_data(2, &costs, &[0; 16], &bad_wrapped(16, 257, 32)),
        protector_data(2, &costs, &[0; 16], &bad_wrapped(16, 32, 31)),
        // No wrapped key.
        protector_data(2, &costs, &[0; 16], &[]),
    ];
    for case in &cases {
        assert!(
            Protector::parse(case).is_err_and(|error| is_damaged(&error)),
            "{case:?}"
        );
    }
    // Raw-key protectors need no costs and take no passphrase.
    let raw = protector_data(3, &[], &[], &wrapped);
    assert!(!Protector::parse(&raw).unwrap().takes_passphrase());
}

#[test]
fn policy_records_are_bounded_and_checked() {
    let wrapped = wrap(&[1; 32], &[2; 64]);
    let many: Vec<&[u8]> = vec![&wrapped; MAX_WRAPPED_KEYS + 1];
    assert!(PolicyData::parse(&policy_data("1111111111111111", &many)).is_err());
    assert!(PolicyData::parse(&policy_data("1111111111111111", &many[1..])).is_ok());
    // An entry without its key.
    let mut out = Vec::new();
    field_bytes(1, b"1111111111111111", &mut out);
    let mut inner = Vec::new();
    field_bytes(1, b"0123456789abcdef", &mut inner);
    field_bytes(3, &inner, &mut out);
    assert!(PolicyData::parse(&out).is_err());
    // A record of another policy.
    let policy = v2_policy(0x02);
    let record = policy_data("1111111111111111", &[&wrapped]);
    assert!(is_damaged(
        &FscryptLock::new(policy, &record, &[]).unwrap_err()
    ));
    // A record of this policy whose protectors take no passphrase.
    let record = policy_data(&policy.key.hex(), &[&wrapped]);
    let raw = protector_data(3, &[], &[], &wrap(&[1; 32], &[2; 32]));
    for protectors in [Vec::new(), vec![raw]] {
        assert!(matches!(
            FscryptLock::new(policy, &record, &protectors),
            Err(DiskError::Refused(_))
        ));
    }
}

#[test]
fn descriptors_are_lowercase_hex_of_two_lengths() {
    assert!(protector::is_descriptor("0123456789abcdef"));
    assert!(protector::is_descriptor(&"a".repeat(32)));
    for name in [
        "",
        "0123456789ABCDEF",
        "0123456789abcde",
        "../../etc/passwd",
        "0123456789abcdeg",
    ] {
        assert!(!protector::is_descriptor(name), "{name}");
    }
}

#[test]
fn the_key_cache_is_bounded_and_cleared() {
    let master = [0x24; 64];
    let key = FolderKey::new(keyed_policy(&master, 0x02), &master).unwrap();
    let keys = FolderKeys::default();
    let id = |index: usize| [u8::try_from(index).unwrap(); 32];
    for index in 0..=MAX_FOLDER_KEYS {
        keys.insert(id(index), key.clone());
    }
    let kept = (0..=MAX_FOLDER_KEYS)
        .filter(|index| keys.get(&id(*index)).is_some())
        .count();
    assert_eq!(kept, MAX_FOLDER_KEYS);
    // The oldest went first.
    assert!(keys.get(&id(0)).is_none());
    keys.clear();
    assert!(keys.get(&id(1)).is_none());
}

#[test]
fn hkdf_sha512_info_separates_the_derived_keys() {
    let prk = hkdf_extract(&[0x24; 64]);
    let mut first = [0; 64];
    let mut second = [0; 64];
    hkdf_expand(&prk, HKDF_PER_FILE_KEY, &[1; 16], &mut first);
    hkdf_expand(&prk, HKDF_PER_FILE_KEY, &[2; 16], &mut second);
    assert_ne!(first, second);
    hkdf_expand(&prk, HKDF_IV_INO_LBLK_64_KEY, &[1; 16], &mut second);
    assert_ne!(first, second);
    // The first 32 bytes of a longer output are those of a shorter one.
    let mut short = [0; 32];
    hkdf_expand(&prk, HKDF_PER_FILE_KEY, &[1; 16], &mut short);
    assert_eq!(short, first[..32]);
}
