//! Tests of the PKCS #12 reader: BER values, the key derivation, the
//! fixture's certificate files and damaged ones.
use proptest::prelude::*;

use super::*;
use crate::archive::vdisk::test_fixtures as fixtures;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

fn kdf(password: &str, salt: &str, id: u8, iterations: u32, len: usize) -> String {
    let mut out = vec![0; len];
    pkcs12_kdf::<Sha1>(
        64,
        &bmp_password(password),
        &hex(salt),
        id,
        iterations,
        &mut out,
        &CancelToken::default(),
    )
    .unwrap();
    out.iter().fold(String::new(), |mut hex, byte| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02X}");
        hex
    })
}

/// The vectors of OpenSSL's tests of the PKCS #12 key derivation
/// (`evpkdf_pkcs12.txt`).
#[test]
fn the_key_derivation_matches_openssl() {
    assert_eq!(
        kdf("smeg", "0A58CF64530D823F", 1, 1, 24),
        "8AAAE6297B6CB04642AB5B077851284EB7128F1A2A7FBCA3"
    );
    assert_eq!(kdf("smeg", "0A58CF64530D823F", 2, 1, 8), "79993DFE048D3B76");
    assert_eq!(
        kdf("queeg", "1682C0FC5B3F7EC5", 1, 1000, 24),
        "483DD6E919D7DE2E8E648BA8F862F3FBFBDC2BCB2C02957F"
    );
}

#[test]
fn costly_or_cancelled_derivations_stop() {
    let mut out = [0; 24];
    let cancel = CancelToken::default();
    let result = pkcs12_kdf::<Sha1>(64, b"\0\0", b"salt", 1, u32::MAX, &mut out, &cancel);
    assert!(matches!(result, Err(CertificateError::Unsupported(_))));
    cancel.cancel();
    let result = pkcs12_kdf::<Sha1>(64, b"\0\0", b"salt", 1, 100_000, &mut out, &cancel);
    assert_eq!(result.unwrap_err(), CertificateError::Cancelled);
}

#[test]
fn ber_values_with_indefinite_lengths_are_read() {
    // SEQUENCE (indefinite) { INTEGER 5, [0] (indefinite) { OCTET STRING
    // (constructed, indefinite) { "ab", "c" } } }, then a trailing byte.
    let data = hex("3080020105A080248004026162040163000000000000FF");
    let (sequence, rest) = read(&data, 0).unwrap();
    assert_eq!(rest, [0xFF]);
    let items = sequence.tagged(SEQUENCE).unwrap().items().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].small().unwrap(), 5);
    let octets = items[1].explicit().unwrap().octets(OCTET_STRING).unwrap();
    assert_eq!(&*octets, b"abc");
}

#[test]
fn damaged_ber_values_are_refused() {
    for data in [
        "",
        "30",
        "3005020105",
        // Indefinite length of a primitive value; without its end.
        "0480",
        "30800201",
        // Long tags, long lengths.
        "1F0100",
        "3085FFFFFFFFFF",
        "3084FFFFFFFF",
    ] {
        assert!(read(&hex(data), 0).is_err(), "{data}");
    }
    // Nesting is bounded.
    let deep = format!(
        "{}{}",
        "3080".repeat(MAX_DEPTH + 2),
        "0000".repeat(MAX_DEPTH + 2)
    );
    assert!(read(&hex(&deep), 0).is_err());
    let fine = format!("{}{}", "3080".repeat(MAX_DEPTH), "0000".repeat(MAX_DEPTH));
    assert!(read(&hex(&fine), 0).is_ok());
}

/// The certificate file `name` of the fixture (`user`, `recovery`,
/// `stranger`).
fn pfx(name: &str) -> Vec<u8> {
    fixtures::vdisk(&format!("efs-{name}.pfx"))
}

fn load(bytes: &[u8], password: &str) -> Result<Vec<Certificate>, CertificateError> {
    load_pkcs12(bytes, password, &CancelToken::default())
}

#[test]
fn the_fixture_certificates_load_with_their_passwords() {
    // user.pfx: 3DES with the PKCS #12 derivation and a SHA-1 MAC; the
    // others PBES2 with AES-256 and a SHA-256 MAC.
    for (name, password, common_name) in [
        ("user", "Zażółć user", "lcmd user"),
        ("recovery", "recovery password", "lcmd recovery agent"),
        ("stranger", "stranger password", "lcmd stranger"),
    ] {
        let certificates = load(&pfx(name), password).unwrap();
        assert_eq!(certificates.len(), 1, "{name}");
        assert_eq!(certificates[0].name(), Some(common_name));
    }
    let user = &load(&pfx("user"), "Zażółć user").unwrap()[0];
    let stranger = &load(&pfx("stranger"), "stranger password").unwrap()[0];
    assert_ne!(user.thumbprint(), stranger.thumbprint());
}

#[test]
fn wrong_passwords_are_named() {
    for (name, password) in [
        ("user", "zażółć user"),
        ("user", ""),
        ("recovery", "Recovery password"),
        ("stranger", "stranger password "),
    ] {
        assert_eq!(
            load(&pfx(name), password).unwrap_err(),
            CertificateError::WrongPassword,
            "{name}"
        );
    }
}

#[test]
fn files_that_are_not_certificates_are_refused() {
    for bytes in [
        Vec::new(),
        b"not a certificate".to_vec(),
        fixtures::vdisk("ntfs-efs.img")[..4096].to_vec(),
        vec![0x30; MAX_PKCS12_BYTES + 1],
    ] {
        assert!(
            matches!(load(&bytes, "x"), Err(CertificateError::Invalid(_))),
            "{:?}",
            &bytes[..bytes.len().min(8)]
        );
    }
    // A truncated file.
    let user = pfx("user");
    assert!(load(&user[..user.len() - 1], "Zażółć user").is_err());
}

#[test]
fn errors_are_translated_sentences() {
    for error in [
        CertificateError::WrongPassword,
        CertificateError::NoKey,
        CertificateError::Invalid(DAMAGED),
        CertificateError::Unsupported(UNSUPPORTED_MODE),
        CertificateError::Cancelled,
    ] {
        assert_ne!(error.to_string(), "");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Damage anywhere in a certificate file neither panics nor loads a
    /// different certificate.
    #[test]
    fn damaged_certificate_files_never_panic(
        legacy in any::<bool>(),
        changes in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
        cut in any::<prop::sample::Index>(),
    ) {
        let (name, password) = if legacy {
            ("user", "Zażółć user")
        } else {
            ("recovery", "recovery password")
        };
        let original = pfx(name);
        let expected = load(&original, password).unwrap()[0].thumbprint().to_owned();
        let mut bytes = original.clone();
        for (at, byte) in changes {
            let at = at.index(bytes.len());
            bytes[at] = byte;
        }
        if let Ok(certificates) = load(&bytes, password) {
            // Only bytes the MAC does not cover changed (or none did).
            for certificate in certificates {
                prop_assert_eq!(certificate.thumbprint(), &expected);
            }
        }
        let _ = load(&original[..cut.index(original.len())], password);
    }
}
