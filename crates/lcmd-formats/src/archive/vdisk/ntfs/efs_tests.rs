//! Tests of the `$EFS` parser, with streams built as Windows lays them out
//! (`efs_make.py` builds the same for the fixture).
#![allow(clippy::cast_possible_truncation, clippy::single_match_else)]
use proptest::prelude::*;

use super::*;

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// A field for `user` (`None`: a credential of another type) with the
/// thumbprint `thumbprint` and the encrypted key `key`.
fn field(user: Option<&str>, thumbprint: &[u8], key: &[u8]) -> Vec<u8> {
    let credential = match user {
        Some(user) => {
            let names = utf16z("{container}");
            let provider = utf16z("Microsoft Enhanced Cryptographic Provider v1.0");
            let display = utf16z(user);
            let thumbprint_at = 20_u32;
            let container_at = thumbprint_at + thumbprint.len() as u32;
            let provider_at = container_at + names.len() as u32;
            let user_at = provider_at + provider.len() as u32;
            let mut header = Vec::new();
            for value in [
                thumbprint_at,
                thumbprint.len() as u32,
                container_at,
                provider_at,
                user_at,
            ] {
                header.extend_from_slice(&value.to_le_bytes());
            }
            header.extend_from_slice(thumbprint);
            header.extend_from_slice(&names);
            header.extend_from_slice(&provider);
            header.extend_from_slice(&display);
            let sid = [1_u8, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
            let header_at = 28 + sid.len() as u32;
            let mut credential = Vec::new();
            for value in [
                header_at + header.len() as u32,
                28,
                3,
                header.len() as u32,
                header_at,
                0,
                0,
            ] {
                credential.extend_from_slice(&value.to_le_bytes());
            }
            credential.extend_from_slice(&sid);
            credential.extend_from_slice(&header);
            credential
        }
        None => {
            let mut credential = Vec::new();
            for value in [28_u32, 0, 1, 0, 0, 0, 0] {
                credential.extend_from_slice(&value.to_le_bytes());
            }
            credential
        }
    };
    let key_at = 20 + credential.len() as u32;
    let mut field = Vec::new();
    for value in [key_at + key.len() as u32, 20, key.len() as u32, key_at, 0] {
        field.extend_from_slice(&value.to_le_bytes());
    }
    field.extend_from_slice(&credential);
    field.extend_from_slice(key);
    field
}

fn array(fields: &[Vec<u8>]) -> Vec<u8> {
    let mut array = (fields.len() as u32).to_le_bytes().to_vec();
    for field in fields {
        array.extend_from_slice(field);
    }
    array
}

/// A `$EFS` stream with the data decryption fields `ddf` and the recovery
/// fields `drf` (`None`: no array).
fn stream(ddf: Option<&[Vec<u8>]>, drf: Option<&[Vec<u8>]>) -> Vec<u8> {
    let mut body = Vec::new();
    let mut offsets = [0_u32; 2];
    for (index, fields) in [ddf, drf].into_iter().enumerate() {
        if let Some(fields) = fields {
            offsets[index] = (HEADER + body.len()) as u32;
            body.extend_from_slice(&array(fields));
        }
    }
    let mut stream = vec![0; HEADER];
    stream[0..4].copy_from_slice(&((HEADER + body.len()) as u32).to_le_bytes());
    stream[0x40..0x44].copy_from_slice(&offsets[0].to_le_bytes());
    stream[0x44..0x48].copy_from_slice(&offsets[1].to_le_bytes());
    stream.extend_from_slice(&body);
    stream
}

#[test]
fn fields_name_their_users_and_thumbprints() {
    let stream = stream(
        Some(&[
            field(Some("ALICE\\alice"), &[1; 20], &[0xAA; 256]),
            field(None, &[], &[0xBB; 128]),
        ]),
        Some(&[field(Some("Administrator"), &[2; 20], &[0xCC; 256])]),
    );
    let fields = parse(&stream).unwrap();
    assert_eq!(fields.len(), 3);
    assert!(!fields[0].recovery && !fields[1].recovery && fields[2].recovery);
    assert_eq!(fields[0].user.as_deref(), Some("ALICE\\alice"));
    assert_eq!(fields[0].thumbprint, Some([1; 20]));
    assert_eq!(fields[0].key, [0xAA; 256]);
    // A credential of another type cannot be matched to a certificate.
    assert_eq!(fields[1].thumbprint, None);
    assert_eq!(fields[1].user, None);
    assert_eq!(fields[2].thumbprint, Some([2; 20]));
    // Without certificates: the users, not the recovery agents.
    let Ok(Unwrapped::Missing(users)) = unwrap(&fields, None) else {
        panic!("missing")
    };
    assert_eq!(users, ["ALICE\\alice"]);
    let empty = Certificates::default();
    assert!(matches!(
        unwrap(&fields, Some(&empty)),
        Ok(Unwrapped::Missing(_))
    ));
    // Trailing bytes past the stated length are ignored.
    let mut longer = stream.clone();
    longer.extend_from_slice(&[0xEE; 40]);
    assert_eq!(parse(&longer).unwrap(), fields);
}

#[test]
fn thumbprints_of_other_sizes_are_kept_unmatched() {
    let stream = stream(Some(&[field(Some("bob"), &[3; 32], &[1; 64])]), None);
    let fields = parse(&stream).unwrap();
    assert_eq!(fields[0].thumbprint, None);
    assert_eq!(fields[0].user.as_deref(), Some("bob"));
}

#[test]
fn damaged_streams_are_refused() {
    let good = stream(Some(&[field(Some("bob"), &[3; 20], &[1; 64])]), None);
    let set = |at: usize, value: u32| {
        let mut stream = good.clone();
        stream[at..at + 4].copy_from_slice(&value.to_le_bytes());
        stream
    };
    let first = HEADER + 4;
    for (what, stream) in [
        ("short", good[..HEADER - 1].to_vec()),
        ("length", set(0, 10)),
        ("length past the end", set(0, good.len() as u32 + 1)),
        ("no arrays", set(0x40, 0)),
        ("array in the header", set(0x40, 8)),
        ("array past the end", set(0x40, u32::MAX)),
        ("too many fields", set(HEADER, MAX_FIELDS + 1)),
        ("more fields than bytes", set(HEADER, 2)),
        ("short field", set(first, 4)),
        ("field past the end", set(first, u32::MAX)),
        ("key past the field", set(first + 12, u32::MAX - 8)),
        ("key size", set(first + 8, u32::MAX)),
        ("credential", set(first + 4, u32::MAX)),
        ("credential length", set(first + 20, 100_000)),
        ("thumbprint header", set(first + 20 + 16, u32::MAX)),
    ] {
        assert_eq!(parse(&stream), Err(DAMAGED), "{what}");
    }
}

#[test]
fn user_names_are_bounded_and_cleaned() {
    let long = "x".repeat(MAX_USER * 2);
    let bytes = stream(Some(&[field(Some(&long), &[3; 20], &[1; 8])]), None);
    assert_eq!(
        parse(&bytes).unwrap()[0].user.as_deref().map(str::len),
        Some(MAX_USER)
    );
    let bytes = stream(Some(&[field(Some("a\nb\u{7}c"), &[3; 20], &[1; 8])]), None);
    assert_eq!(parse(&bytes).unwrap()[0].user.as_deref(), Some("abc"));
    let fields = [
        field(Some("same"), &[3; 20], &[1; 8]),
        field(Some("same"), &[4; 20], &[1; 8]),
    ];
    let fields = parse(&stream_of(&fields)).unwrap();
    let Ok(Unwrapped::Missing(users)) = unwrap(&fields, None) else {
        panic!("missing")
    };
    assert_eq!(users, ["same"]);
}

fn stream_of(fields: &[Vec<u8>]) -> Vec<u8> {
    stream(Some(fields), None)
}

proptest! {
    /// Any bytes, and any damage to a valid stream: fields or a refusal,
    /// never a panic.
    #[test]
    fn any_stream_parses_or_is_refused(
        bytes in proptest::collection::vec(any::<u8>(), 0..400),
        changes in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..10),
    ) {
        let _ = parse(&bytes);
        let mut bytes = stream(
            Some(&[field(Some("bob"), &[3; 20], &[1; 64]), field(None, &[], &[2; 8])]),
            Some(&[field(Some("agent"), &[4; 20], &[5; 64])]),
        );
        for (at, byte) in changes {
            let at = at.index(bytes.len());
            bytes[at] = byte;
        }
        if let Ok(fields) = parse(&bytes) {
            prop_assert!(fields.len() <= 2 * MAX_FIELDS as usize);
            let _ = unwrap(&fields, None);
        }
    }
}
