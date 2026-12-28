//! Tests of the certificate extractor. The fixtures are made by
//! `fixtures/generate.sh` (see the README there); unencrypted private keys
//! are built here by hand so that no usable key is committed.

use std::fmt::Write as _;
use std::io::Cursor;
use std::time::{Duration, Instant};

use base64::Engine as _;
use proptest::prelude::*;

use super::*;
use crate::tools::metadata::{DisplayContext, Metadata, extract, format_utc_iso};

const CA: &[u8] = include_bytes!("fixtures/ca.crt");
const LEAF: &[u8] = include_bytes!("fixtures/leaf.crt");
const LEAF_DER: &[u8] = include_bytes!("fixtures/leaf.der");
const EXPIRED: &[u8] = include_bytes!("fixtures/expired.crt");
const FUTURE: &[u8] = include_bytes!("fixtures/future.crt");
const CHAIN: &[u8] = include_bytes!("fixtures/chain.pem");
const CHAIN_P7B: &[u8] = include_bytes!("fixtures/chain.p7b");
const CHAIN_PEM_P7B: &[u8] = include_bytes!("fixtures/chain-pem.p7b");
const CLEAR_P12: &[u8] = include_bytes!("fixtures/clear-certs.p12");
const ENCRYPTED_P12: &[u8] = include_bytes!("fixtures/encrypted.p12");
const REQUEST: &[u8] = include_bytes!("fixtures/request.csr");
const CRL: &[u8] = include_bytes!("fixtures/revoked.crl");
const PUBLIC_KEY: &[u8] = include_bytes!("fixtures/public-key.pem");
const ENCRYPTED_KEY: &[u8] = include_bytes!("fixtures/encrypted-key.pem");
const LEGACY_KEY: &[u8] = include_bytes!("fixtures/legacy-encrypted-key.pem");

/// 2026-12-22 00:00:00 UTC.
const NOW: i64 = 1_797_897_600;
const DAY: i64 = 86_400;
const LEAF_FROM: i64 = 1_735_689_600; // 2025-01-01
const LEAF_UNTIL: i64 = 4_891_363_200; // 2125-01-01
const LEAF_SHA256: &str = "57:05:61:F8:D7:F8:FA:3F:E8:E6:6D:D2:5F:C2:94:E5:06:68:A9:23:3B:FB:AF:ED:B3:BA:70:DF:3A:4D:5E:81";

fn run(bytes: &[u8], name: &str) -> Option<Metadata> {
    extract(Cursor::new(bytes), name, &MetadataLimits::default()).expect("in-memory read")
}

fn certificate(bytes: &[u8], name: &str) -> Metadata {
    let metadata = run(bytes, name).unwrap_or_else(|| panic!("no metadata for {name}"));
    assert_eq!(metadata.kind, MetadataKind::Certificate, "{metadata:#?}");
    metadata
}

fn shown_at(value: &MetadataValue, now: i64) -> String {
    value.display_with(&DisplayContext {
        format_size: &|bytes| format!("{bytes} B"),
        format_utc: &format_utc_iso,
        now,
    })
}

fn text(metadata: &Metadata, key: &str) -> String {
    let field = metadata
        .field(key)
        .unwrap_or_else(|| panic!("missing {key} in {metadata:#?}"));
    shown_at(&field.value, NOW)
}

/// Every displayed value of every group.
fn all_text(metadata: &Metadata) -> String {
    metadata
        .groups
        .iter()
        .flat_map(|group| &group.fields)
        .fold(String::new(), |mut text, field| {
            let _ = writeln!(text, "{}: {}", field.label, shown_at(&field.value, NOW));
            text
        })
}

fn keys_of(group: &MetadataGroup) -> Vec<&str> {
    group
        .fields
        .iter()
        .map(|field| field.key.as_ref())
        .collect()
}

fn pem(label: &str, der: &[u8]) -> Vec<u8> {
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let mut text = format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        text.push_str(std::str::from_utf8(line).unwrap());
        text.push('\n');
    }
    let _ = writeln!(text, "-----END {label}-----");
    text.into_bytes()
}

// ---- status ------------------------------------------------------------------

#[test]
fn status_follows_the_injected_now() {
    let status = |now| validity_status(LEAF_FROM, LEAF_UNTIL, now);
    assert_eq!(status(NOW), ValidityStatus::Valid);
    assert_eq!(status(LEAF_FROM), ValidityStatus::Valid);
    assert_eq!(
        status(LEAF_UNTIL - 5 * DAY),
        ValidityStatus::ExpiresSoon { days: 5 }
    );
    assert_eq!(
        status(LEAF_UNTIL - 29 * DAY - 1),
        ValidityStatus::ExpiresSoon { days: 29 }
    );
    assert_eq!(status(LEAF_UNTIL - 30 * DAY), ValidityStatus::Valid);
    assert_eq!(status(LEAF_UNTIL), ValidityStatus::ExpiresSoon { days: 0 });
    assert_eq!(
        status(LEAF_UNTIL + 1),
        ValidityStatus::Expired {
            on: LEAF_UNTIL,
            days: 0
        }
    );
    assert_eq!(
        status(LEAF_UNTIL + 3 * DAY),
        ValidityStatus::Expired {
            on: LEAF_UNTIL,
            days: 3
        }
    );
    assert_eq!(
        status(LEAF_FROM - 1),
        ValidityStatus::NotYetValid { from: LEAF_FROM }
    );
}

#[test]
fn status_text_and_tone() {
    let value = MetadataValue::Validity {
        not_before: LEAF_FROM,
        not_after: LEAF_UNTIL,
    };
    assert_eq!(shown_at(&value, NOW), "Valid");
    assert_eq!(value.tone(NOW), ValueTone::Good);
    let soon = LEAF_UNTIL - 5 * DAY;
    assert_eq!(shown_at(&value, soon), "Valid, expires in 5 days");
    assert_eq!(value.tone(soon), ValueTone::Warning);
    assert_eq!(
        shown_at(&value, LEAF_UNTIL - DAY),
        "Valid, expires in 1 day"
    );
    assert_eq!(
        shown_at(&value, LEAF_UNTIL - 60),
        "Valid, expires in less than a day"
    );
    let later = LEAF_UNTIL + 10 * DAY;
    assert_eq!(
        shown_at(&value, later),
        "Expired on 2125-01-01 00:00:00 UTC (10 days ago)"
    );
    assert_eq!(value.tone(later), ValueTone::Error);
    assert_eq!(
        shown_at(&value, LEAF_UNTIL + 60),
        "Expired on 2125-01-01 00:00:00 UTC (less than a day ago)"
    );
    let early = LEAF_FROM - DAY;
    assert_eq!(
        shown_at(&value, early),
        "Not valid yet (valid from 2025-01-01 00:00:00 UTC)"
    );
    assert_eq!(value.tone(early), ValueTone::Warning);
    assert_eq!(MetadataValue::Integer(1).tone(NOW), ValueTone::Normal);
}

// ---- certificates ----------------------------------------------------------

#[test]
fn leaf_certificate_puts_status_and_name_first() {
    let metadata = certificate(LEAF, "leaf.crt");
    let group = &metadata.groups[0];
    assert_eq!(group.title, "Certificate");
    assert!(group.description.is_some());
    assert_eq!(
        &keys_of(group)[..4],
        &[
            "certificate.status",
            "certificate.common_name",
            "certificate.alt_names",
            "certificate.issuer"
        ]
    );
    assert_eq!(text(&metadata, "certificate.status"), "Valid");
    assert_eq!(
        text(&metadata, "certificate.common_name"),
        "www.example.test"
    );
    assert_eq!(
        text(&metadata, "certificate.alt_names"),
        "www.example.test, example.test, 192.0.2.1, admin@example.test, https://example.test/, +3 more"
    );
    assert_eq!(
        text(&metadata, "certificate.issuer"),
        "lcmd Test Root CA (lcmd tests)"
    );
    assert!(metadata.field("certificate.self_signed").is_none());
    assert_eq!(
        text(&metadata, "certificate.not_before"),
        "2025-01-01 00:00:00 UTC"
    );
    assert_eq!(
        text(&metadata, "certificate.not_after"),
        "2125-01-01 00:00:00 UTC"
    );
    assert_eq!(text(&metadata, "certificate.organization"), "Example Org");
    assert_eq!(text(&metadata, "certificate.organizational_unit"), "Web");
    assert_eq!(
        text(&metadata, "certificate.subject"),
        "CN=www.example.test, OU=Web, O=Example Org, L=Warsaw, ST=Mazovia, C=PL"
    );
    assert_eq!(text(&metadata, "certificate.serial"), "10:00:A1:B2:C3");
    assert_eq!(text(&metadata, "certificate.public_key"), "RSA 2048 bits");
    assert_eq!(
        text(&metadata, "certificate.signature_algorithm"),
        "ECDSA with SHA-256"
    );
    assert_eq!(text(&metadata, "certificate.authority"), "No (end entity)");
    assert_eq!(
        text(&metadata, "certificate.key_usage"),
        "Digital signature, Key encipherment"
    );
    assert_eq!(
        text(&metadata, "certificate.extended_key_usage"),
        "TLS server authentication, TLS client authentication"
    );
    assert_eq!(text(&metadata, "certificate.sha256"), LEAF_SHA256);
    assert_eq!(
        text(&metadata, "certificate.sha1"),
        "9F:29:1C:4C:35:FA:9E:09:C2:F7:69:A7:12:77:06:A0:BA:98:29:70"
    );
    assert!(
        metadata
            .field("certificate.sha256")
            .unwrap()
            .value
            .is_monospace()
    );
    assert_eq!(text(&metadata, "certificate.version"), "3");
    assert_eq!(text(&metadata, "certificate_file.format"), "PEM");
    assert_eq!(text(&metadata, "certificate_file.certificates"), "1");
    assert_eq!(metadata.groups.last().unwrap().title, "Certificate file");
}

#[test]
fn self_signed_ca() {
    let metadata = certificate(CA, "ca.pem");
    assert_eq!(
        text(&metadata, "certificate.common_name"),
        "lcmd Test Root CA"
    );
    assert!(text(&metadata, "certificate.self_signed").starts_with("Yes"));
    assert_eq!(
        text(&metadata, "certificate.authority"),
        "Yes, path length up to 1"
    );
    assert_eq!(text(&metadata, "certificate.public_key"), "EC P-256");
    assert_eq!(
        text(&metadata, "certificate.key_usage"),
        "Certificate signing, CRL signing"
    );
    assert!(metadata.field("certificate.alt_names").is_none());
}

#[test]
fn expired_and_not_yet_valid_certificates() {
    let expired = certificate(EXPIRED, "expired.cer");
    assert_eq!(
        text(&expired, "certificate.status"),
        "Expired on 2001-01-01 00:00:00 UTC (9486 days ago)"
    );
    assert_eq!(text(&expired, "certificate.public_key"), "Ed25519");
    assert_eq!(
        text(&expired, "certificate.signature_algorithm"),
        "ECDSA with SHA-256"
    );
    let future = certificate(FUTURE, "future.crt");
    assert_eq!(
        text(&future, "certificate.status"),
        "Not valid yet (valid from 2100-01-01 00:00:00 UTC)"
    );
    assert_eq!(text(&future, "certificate.public_key"), "EC P-384");
    assert!(future.field("certificate.organization").is_none());
}

#[test]
fn chain_lists_the_leaf_first_in_either_order() {
    let reversed = [CA, LEAF].concat();
    for (bytes, name) in [(CHAIN.to_vec(), "chain.pem"), (reversed, "ca-bundle.crt")] {
        let metadata = certificate(&bytes, name);
        assert_eq!(metadata.groups[0].title, "Certificate 1 of 2");
        assert_eq!(metadata.groups[1].title, "Certificate 2 of 2");
        assert_eq!(
            text(&metadata, "certificate.common_name"),
            "www.example.test"
        );
        assert_eq!(
            metadata.groups[1].fields[1].value,
            MetadataValue::Text("lcmd Test Root CA".to_owned())
        );
        assert_eq!(text(&metadata, "certificate_file.certificates"), "2");
    }
}

#[test]
fn der_certificate_by_content_and_by_name() {
    for name in ["leaf.der", "leaf.cer", "certificate"] {
        let metadata = certificate(LEAF_DER, name);
        assert_eq!(text(&metadata, "certificate_file.format"), "DER");
        assert_eq!(text(&metadata, "certificate.sha256"), LEAF_SHA256);
    }
}

#[test]
fn pkcs7_bundles_in_der_and_pem() {
    for (bytes, name) in [(CHAIN_P7B, "chain.p7b"), (CHAIN_PEM_P7B, "chain.p7c")] {
        let metadata = certificate(bytes, name);
        assert_eq!(text(&metadata, "certificate_file.format"), "PKCS#7");
        assert_eq!(text(&metadata, "certificate_file.certificates"), "2");
        assert_eq!(
            text(&metadata, "certificate.common_name"),
            "www.example.test"
        );
    }
    // Detected by content without an extension.
    let metadata = certificate(CHAIN_P7B, "bundle");
    assert_eq!(text(&metadata, "certificate_file.format"), "PKCS#7");
}

#[test]
fn pkcs12_with_clear_certificates() {
    let metadata = certificate(CLEAR_P12, "identity.pfx");
    assert_eq!(text(&metadata, "certificate_file.format"), "PKCS#12");
    assert_eq!(text(&metadata, "certificate_file.certificates"), "2");
    assert_eq!(
        text(&metadata, "certificate.common_name"),
        "www.example.test"
    );
    assert_eq!(text(&metadata, "pkcs12.mac"), "SHA-256, 2048 iterations");
    assert_eq!(text(&metadata, "pkcs12.encrypted_certificates"), "No");
    assert_eq!(text(&metadata, "pkcs12.private_keys"), "1");
    assert_eq!(
        text(&metadata, "pkcs12.keys_encrypted"),
        "Yes (AES-256-CBC)"
    );
    assert!(metadata.field("pkcs12.password").is_none());
}

#[test]
fn pkcs12_with_encrypted_certificates() {
    let metadata = certificate(ENCRYPTED_P12, "identity.p12");
    assert_eq!(metadata.groups.len(), 1);
    assert_eq!(text(&metadata, "certificate_file.certificates"), "0");
    assert_eq!(
        text(&metadata, "pkcs12.encrypted_certificates"),
        "Yes (AES-256-CBC)"
    );
    assert!(metadata.field("pkcs12.password").is_some());
    // By content too.
    let metadata = certificate(ENCRYPTED_P12, "download");
    assert_eq!(text(&metadata, "certificate_file.format"), "PKCS#12");
}

#[test]
fn request_and_revocation_list() {
    let request = certificate(REQUEST, "server.csr");
    assert_eq!(request.groups[0].title, "Certificate request");
    assert_eq!(text(&request, "request.common_name"), "csr.example.test");
    assert_eq!(text(&request, "request.alt_names"), "csr.example.test");
    assert_eq!(text(&request, "request.public_key"), "RSA 2048 bits");
    assert_eq!(
        text(&request, "request.signature_algorithm"),
        "RSA with SHA-256"
    );
    assert_eq!(text(&request, "certificate_file.format"), "PEM");
    assert!(request.field("certificate_file.certificates").is_none());

    let crl = certificate(CRL, "revoked.crl");
    assert_eq!(crl.groups[0].title, "Revocation list");
    assert_eq!(text(&crl, "crl.issuer"), "lcmd Test Root CA (lcmd tests)");
    assert_eq!(text(&crl, "crl.revoked"), "1");
    assert_eq!(text(&crl, "crl.number"), "10:00");
    assert!(crl.field("crl.next_update").is_some());
}

#[test]
fn public_and_encrypted_keys() {
    let public = certificate(PUBLIC_KEY, "key.pub.pem");
    assert_eq!(text(&public, "public_key.type"), "RSA 2048 bits");
    assert_eq!(text(&public, "public_key.format"), "SubjectPublicKeyInfo");

    let encrypted = certificate(ENCRYPTED_KEY, "server.key");
    assert_eq!(encrypted.groups[0].title, "Private key");
    assert_eq!(text(&encrypted, "key.encrypted"), "Yes (AES-256-CBC)");
    assert_eq!(text(&encrypted, "key.type"), "Unknown (encrypted)");
    assert_eq!(text(&encrypted, "key.format"), "PKCS#8");

    let legacy = certificate(LEGACY_KEY, "server.key");
    assert_eq!(text(&legacy, "key.encrypted"), "Yes (AES-128-CBC)");
    assert_eq!(text(&legacy, "key.type"), "RSA");
    assert_eq!(text(&legacy, "key.format"), "PKCS#1");
}

/// A key's private part: a pattern that must never show up.
const SECRET: [u8; 32] = [0x5A; 32];

fn assert_secret_hidden(metadata: &Metadata) {
    let shown = all_text(metadata).to_ascii_uppercase();
    for needle in ["5A:5A", "5A5A", "WLPAWLPA", "ZZZZ"] {
        assert!(!shown.contains(needle), "key material shown: {shown}");
    }
}

#[test]
fn unencrypted_private_keys_show_no_key_material() {
    // PKCS#8 Ed25519: SEQUENCE { 0, { 1.3.101.112 }, OCTET STRING { OCTET STRING key } }
    let mut ed25519 = vec![
        0x30, 0x2E, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    ed25519.extend_from_slice(&SECRET);
    let metadata = certificate(&pem("PRIVATE KEY", &ed25519), "ed25519.key");
    assert_eq!(text(&metadata, "key.type"), "Ed25519");
    assert_eq!(text(&metadata, "key.encrypted"), "No");
    assert_eq!(text(&metadata, "key.format"), "PKCS#8");
    assert_secret_hidden(&metadata);
    // The same in DER.
    let metadata = certificate(&ed25519, "ed25519.der");
    assert_eq!(text(&metadata, "key.type"), "Ed25519");
    assert_secret_hidden(&metadata);

    // PKCS#1 RSA: SEQUENCE { 0, n (1024 bits), e, d … } with d the secret.
    let mut body = vec![0x02, 0x01, 0x00, 0x02, 0x81, 0x81, 0x00, 0xC0];
    body.extend_from_slice(&[0x11; 127]);
    body.extend_from_slice(&[0x02, 0x03, 0x01, 0x00, 0x01, 0x02, 0x20]);
    body.extend_from_slice(&SECRET);
    let mut rsa = vec![0x30, 0x81, u8::try_from(body.len()).unwrap()];
    rsa.extend_from_slice(&body);
    let metadata = certificate(&pem("RSA PRIVATE KEY", &rsa), "rsa.pem");
    assert_eq!(text(&metadata, "key.type"), "RSA 1024 bits");
    assert_eq!(text(&metadata, "key.format"), "PKCS#1");
    assert_secret_hidden(&metadata);

    // SEC 1 EC: SEQUENCE { 1, OCTET STRING key, [0] { P-256 } }
    let mut ec = vec![0x30, 0x31, 0x02, 0x01, 0x01, 0x04, 0x20];
    ec.extend_from_slice(&SECRET);
    ec.extend_from_slice(&[
        0xA0, 0x0A, 0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07,
    ]);
    let metadata = certificate(&pem("EC PRIVATE KEY", &ec), "ec.key");
    assert_eq!(text(&metadata, "key.type"), "EC P-256");
    assert_eq!(text(&metadata, "key.format"), "SEC 1");
    assert_secret_hidden(&metadata);

    // OpenSSH: magic, "none", "none", "", 1 key, public blob, private blob.
    let string = |bytes: &[u8]| {
        let mut out = u32::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(bytes);
        out
    };
    let mut ssh = b"openssh-key-v1\0".to_vec();
    ssh.extend(string(b"none"));
    ssh.extend(string(b"none"));
    ssh.extend(string(b""));
    ssh.extend(1_u32.to_be_bytes());
    ssh.extend(string(
        &[string(b"ssh-ed25519"), string(&[0x22; 32])].concat(),
    ));
    ssh.extend(string(&SECRET));
    let metadata = certificate(&pem("OPENSSH PRIVATE KEY", &ssh), "id_ed25519");
    assert_eq!(text(&metadata, "key.type"), "ssh-ed25519");
    assert_eq!(text(&metadata, "key.encrypted"), "No");
    assert_eq!(text(&metadata, "key.format"), "OpenSSH");
    assert_secret_hidden(&metadata);
}

#[test]
fn key_containers_show_only_short_values() {
    // Keys in PKCS#12 and encrypted key files are counted and named, never
    // decoded: no value is longer than a fingerprint.
    for (bytes, name) in [
        (CLEAR_P12, "a.p12"),
        (ENCRYPTED_P12, "b.p12"),
        (ENCRYPTED_KEY, "c.key"),
        (LEGACY_KEY, "d.key"),
    ] {
        let metadata = certificate(bytes, name);
        for field in metadata.groups.iter().flat_map(|group| &group.fields) {
            let shown = shown_at(&field.value, NOW);
            assert!(shown.len() < 200, "{}: {shown}", field.key);
        }
    }
}

#[test]
fn certificate_bundle_with_garbage_block_and_other_contents() {
    let mut bytes = LEAF.to_vec();
    bytes.extend_from_slice(
        b"-----BEGIN CERTIFICATE-----\nnot base64!\n-----END CERTIFICATE-----\n",
    );
    bytes.extend_from_slice(
        b"-----BEGIN EC PARAMETERS-----\nBggqhkjOPQMBBw==\n-----END EC PARAMETERS-----\n",
    );
    let metadata = certificate(&bytes, "mixed.pem");
    assert_eq!(text(&metadata, "certificate_file.certificates"), "1");
    assert_eq!(text(&metadata, "certificate_file.unreadable"), "1");
    assert_eq!(text(&metadata, "certificate_file.other"), "EC PARAMETERS");
}

#[test]
fn garbage_named_like_a_certificate_is_not_a_certificate() {
    let text_file = run(b"hello world\nthis is not a certificate\n", "fake.pem").unwrap();
    assert_eq!(text_file.kind, MetadataKind::Text);
    let binary: Vec<u8> = (0..2048_u32)
        .map(|n| (n * 7 + 3).to_le_bytes()[0])
        .collect();
    assert!(
        run(&binary, "fake.crt").is_none_or(|metadata| metadata.kind != MetadataKind::Certificate)
    );
    let der_like = [0x30, 0x03, 0x02, 0x01, 0x05];
    assert!(
        run(&der_like, "fake.der")
            .is_none_or(|metadata| metadata.kind != MetadataKind::Certificate)
    );
}

#[test]
fn preamble_before_the_block_is_skipped() {
    let mut bytes = b"Bag Attributes\n    friendlyName: Example\n".to_vec();
    bytes.extend_from_slice(&b"x".repeat(2000));
    bytes.push(b'\n');
    bytes.extend_from_slice(LEAF);
    let metadata = certificate(&bytes, "exported.pem");
    assert_eq!(
        text(&metadata, "certificate.common_name"),
        "www.example.test"
    );
}

#[test]
fn big_bundles_are_capped() {
    let bytes = LEAF.repeat(120);
    let metadata = certificate(&bytes, "ca-bundle.crt");
    let detailed = metadata
        .groups
        .iter()
        .filter(|group| group.title.starts_with("Certificate ") && group.title.contains(" of "))
        .count();
    assert_eq!(detailed, MAX_DETAILED);
    let more = metadata.group("More certificates").unwrap();
    assert_eq!(more.fields.len(), MAX_CERTIFICATES - MAX_DETAILED);
    assert_eq!(more.fields[0].label, "www.example.test");
    assert_eq!(text(&metadata, "certificate_file.certificates"), "120");
    assert!(metadata.field("certificate_file.truncated").is_some());

    // Past the read budget: only the first MiB is read.
    let huge = LEAF.repeat(1000);
    let start = Instant::now();
    let metadata = certificate(&huge, "huge.pem");
    assert!(metadata.field("certificate_file.truncated").is_some());
    assert!(start.elapsed() < Duration::from_secs(20));
}

// ---- robustness --------------------------------------------------------------

fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("leaf.crt", LEAF.to_vec()),
        ("leaf.der", LEAF_DER.to_vec()),
        ("chain.p7b", CHAIN_P7B.to_vec()),
        ("chain.p7c", CHAIN_PEM_P7B.to_vec()),
        ("a.p12", CLEAR_P12.to_vec()),
        ("b.pfx", ENCRYPTED_P12.to_vec()),
        ("r.csr", REQUEST.to_vec()),
        ("r.crl", CRL.to_vec()),
        ("k.key", ENCRYPTED_KEY.to_vec()),
        ("l.key", LEGACY_KEY.to_vec()),
        ("p.pem", PUBLIC_KEY.to_vec()),
        ("ca.crt", CA.to_vec()),
    ]
}

/// The DER inside a fixture (PEM decoded), so corruption hits the ASN.1.
fn der_of(bytes: &[u8]) -> Vec<u8> {
    let (blocks, _) = pem::blocks(bytes, 1);
    blocks
        .into_iter()
        .next()
        .and_then(|block| block.der)
        .unwrap_or_else(|| bytes.to_vec())
}

#[test]
fn every_truncation_is_handled() {
    for (name, bytes) in fixtures() {
        let der = der_of(&bytes);
        for len in 0..der.len() {
            let start = Instant::now();
            let _ = run(&der[..len], name);
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "{name} cut at {len}"
            );
        }
        for len in (0..bytes.len()).step_by(7) {
            let _ = run(&bytes[..len], name);
        }
    }
}

fn wrap(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = content.len();
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap());
    } else {
        out.push(0x82);
        out.extend(u16::try_from(len).unwrap().to_be_bytes());
    }
    out.extend_from_slice(content);
    out
}

#[test]
fn huge_lengths_and_deep_nesting() {
    // Lengths far past the end, and five-byte lengths.
    for header in [
        &[0x30, 0x84, 0x7F, 0xFF, 0xFF, 0xFF][..],
        &[0x30, 0x85, 0x01, 0x00, 0x00, 0x00, 0x00][..],
        &[
            0x30, 0x82, 0xFF, 0xFF, 0x02, 0x01, 0x03, 0x30, 0x84, 0xFF, 0xFF, 0xFF, 0xFF,
        ][..],
    ] {
        for name in ["x.der", "x.p12", "x.p7b"] {
            let _ = run(header, name);
        }
    }
    // Deep indefinite nesting in PKCS#12, PKCS#7, certificate and key shapes.
    let mut deep = vec![0x30, 0x80, 0x02, 0x01, 0x03];
    deep.extend([0x30, 0x80].repeat(50_000));
    deep.extend([0, 0].repeat(50_000));
    let start = Instant::now();
    let _ = run(&deep, "deep.p12");
    let _ = run(&pem("PKCS7", &deep), "deep.p7b");
    let _ = run(&pem("CERTIFICATE", &deep), "deep.pem");
    let _ = run(&pem("PRIVATE KEY", &deep), "deep.key");
    assert!(start.elapsed() < Duration::from_secs(10));

    // A PKCS#12 whose bags nest SafeContents inside SafeContents.
    let oid = [
        0x06, 0x0B, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x0C, 0x0A, 0x01, 0x06,
    ];
    let mut bags = vec![0x30, 0x00];
    while bags.len() < 30_000 {
        let mut bag = oid.to_vec();
        bag.extend(wrap(der::CONTEXT_0, &bags));
        bags = wrap(der::SEQUENCE, &wrap(der::SEQUENCE, &bag));
    }
    let content_info = |content: &[u8]| {
        let mut info = vec![
            0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x01,
        ];
        info.extend(wrap(der::CONTEXT_0, &wrap(der::OCTET_STRING, content)));
        wrap(der::SEQUENCE, &info)
    };
    let sections = wrap(der::SEQUENCE, &content_info(&bags));
    let mut pfx = vec![0x02, 0x01, 0x03];
    pfx.extend(content_info(&sections));
    let start = Instant::now();
    let metadata = certificate(&wrap(der::SEQUENCE, &pfx), "bags.p12");
    assert_eq!(text(&metadata, "certificate_file.format"), "PKCS#12");
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn detection_survives_huge_serial_lengths_and_extreme_dates() {
    // A version 1 certificate header whose serial claims 4 GiB.
    let header = [
        0x30, 0x84, 0x00, 0x00, 0x01, 0x00, 0x30, 0x84, 0x00, 0x00, 0x00, 0xF0, 0x02, 0x84, 0xFF,
        0xFF, 0xFF, 0xFF, 0x30,
    ];
    assert!(!looks_like_x509(&header));
    let _ = run(&header, "x");
    assert_eq!(
        validity_status(0, i64::MIN, i64::MAX),
        ValidityStatus::Expired {
            on: i64::MIN,
            days: i64::MAX / DAY
        }
    );
    assert_eq!(
        validity_status(i64::MIN, i64::MAX, i64::MIN),
        ValidityStatus::Valid
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn corrupted_certificates_never_panic(
        index in 0_usize..12,
        pem_form in any::<bool>(),
        cut in any::<prop::sample::Index>(),
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..12),
    ) {
        let fixtures = fixtures();
        let (name, bytes) = &fixtures[index % fixtures.len()];
        let mut bytes = if pem_form { bytes.clone() } else { der_of(bytes) };
        for (at, value) in edits {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        let len = cut.index(bytes.len() + 1);
        bytes.truncate(len);
        let start = Instant::now();
        let _ = run(&bytes, name);
        prop_assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn random_bytes_never_panic(
        bytes in prop::collection::vec(any::<u8>(), 0..2048),
        name in prop::sample::select(vec!["a.pem", "a.der", "a.p12", "a.p7b", "a.key", "a"]),
    ) {
        let mut der = vec![0x30, 0x82];
        der.extend(u16::try_from(bytes.len()).unwrap().to_be_bytes());
        der.extend_from_slice(&bytes);
        let _ = run(&der, name);
        let _ = run(&pem("CERTIFICATE", &der), name);
        let _ = run(&bytes, name);
    }
}
