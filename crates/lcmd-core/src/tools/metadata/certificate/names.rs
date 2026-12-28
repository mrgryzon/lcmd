//! Readable names of the object identifiers shown: algorithms, curves,
//! extended key usages. Unknown identifiers are shown in dotted form.

use x509_cert::der::oid::ObjectIdentifier;

use super::der::{self, Tlv};
use crate::i18n::{Fill, gettext};

/// Signature and hash algorithms, ciphers and MACs (not translated: they are
/// names).
const ALGORITHMS: &[(&str, &str)] = &[
    ("1.2.840.113549.1.1.1", "RSA"),
    ("1.2.840.113549.1.1.4", "RSA with MD5"),
    ("1.2.840.113549.1.1.5", "RSA with SHA-1"),
    ("1.2.840.113549.1.1.10", "RSA-PSS"),
    ("1.2.840.113549.1.1.11", "RSA with SHA-256"),
    ("1.2.840.113549.1.1.12", "RSA with SHA-384"),
    ("1.2.840.113549.1.1.13", "RSA with SHA-512"),
    ("1.2.840.113549.1.1.14", "RSA with SHA-224"),
    ("1.2.840.10045.2.1", "EC"),
    ("1.2.840.10045.4.1", "ECDSA with SHA-1"),
    ("1.2.840.10045.4.3.1", "ECDSA with SHA-224"),
    ("1.2.840.10045.4.3.2", "ECDSA with SHA-256"),
    ("1.2.840.10045.4.3.3", "ECDSA with SHA-384"),
    ("1.2.840.10045.4.3.4", "ECDSA with SHA-512"),
    ("1.2.840.10040.4.1", "DSA"),
    ("1.2.840.10040.4.3", "DSA with SHA-1"),
    ("2.16.840.1.101.3.4.3.2", "DSA with SHA-256"),
    ("1.3.101.110", "X25519"),
    ("1.3.101.111", "X448"),
    ("1.3.101.112", "Ed25519"),
    ("1.3.101.113", "Ed448"),
    ("2.16.840.1.101.3.4.3.17", "ML-DSA-44"),
    ("2.16.840.1.101.3.4.3.18", "ML-DSA-65"),
    ("2.16.840.1.101.3.4.3.19", "ML-DSA-87"),
    ("1.2.643.7.1.1.1.1", "GOST R 34.10-2012 (256 bits)"),
    ("1.2.156.10197.1.501", "SM2 with SM3"),
    // Hashes and MACs.
    ("1.2.840.113549.2.5", "MD5"),
    ("1.3.14.3.2.26", "SHA-1"),
    ("2.16.840.1.101.3.4.2.1", "SHA-256"),
    ("2.16.840.1.101.3.4.2.2", "SHA-384"),
    ("2.16.840.1.101.3.4.2.3", "SHA-512"),
    ("2.16.840.1.101.3.4.2.4", "SHA-224"),
    ("1.2.840.113549.2.7", "HMAC SHA-1"),
    ("1.2.840.113549.2.9", "HMAC SHA-256"),
    ("1.2.840.113549.2.10", "HMAC SHA-384"),
    ("1.2.840.113549.2.11", "HMAC SHA-512"),
    // Ciphers.
    ("2.16.840.1.101.3.4.1.2", "AES-128-CBC"),
    ("2.16.840.1.101.3.4.1.22", "AES-192-CBC"),
    ("2.16.840.1.101.3.4.1.42", "AES-256-CBC"),
    ("2.16.840.1.101.3.4.1.6", "AES-128-GCM"),
    ("2.16.840.1.101.3.4.1.46", "AES-256-GCM"),
    ("1.2.840.113549.3.7", "3DES-CBC"),
    ("1.3.14.3.2.7", "DES-CBC"),
    ("1.2.840.113549.3.2", "RC2-CBC"),
    // PKCS#5 and PKCS#12 password-based encryption.
    ("1.2.840.113549.1.5.3", "PBE with MD5 and DES-CBC"),
    ("1.2.840.113549.1.5.10", "PBE with SHA-1 and DES-CBC"),
    ("1.2.840.113549.1.5.13", "PBES2"),
    ("1.2.840.113549.1.5.14", "PBMAC1"),
    ("1.2.840.113549.1.12.1.1", "PBE with SHA-1 and 128-bit RC4"),
    ("1.2.840.113549.1.12.1.2", "PBE with SHA-1 and 40-bit RC4"),
    ("1.2.840.113549.1.12.1.3", "PBE with SHA-1 and 3DES"),
    ("1.2.840.113549.1.12.1.4", "PBE with SHA-1 and 2-key 3DES"),
    ("1.2.840.113549.1.12.1.5", "PBE with SHA-1 and 128-bit RC2"),
    ("1.2.840.113549.1.12.1.6", "PBE with SHA-1 and 40-bit RC2"),
];

/// Elliptic curves.
const CURVES: &[(&str, &str)] = &[
    ("1.2.840.10045.3.1.7", "P-256"),
    ("1.3.132.0.34", "P-384"),
    ("1.3.132.0.35", "P-521"),
    ("1.3.132.0.10", "secp256k1"),
    ("1.2.840.10045.3.1.1", "P-192"),
    ("1.3.132.0.33", "P-224"),
    ("1.3.36.3.3.2.8.1.1.7", "brainpoolP256r1"),
    ("1.3.36.3.3.2.8.1.1.11", "brainpoolP384r1"),
    ("1.3.36.3.3.2.8.1.1.13", "brainpoolP512r1"),
    ("1.2.156.10197.1.301", "SM2"),
];

pub(super) const RSA: &str = "1.2.840.113549.1.1.1";
pub(super) const RSA_PSS: &str = "1.2.840.113549.1.1.10";
pub(super) const EC: &str = "1.2.840.10045.2.1";
pub(super) const DSA: &str = "1.2.840.10040.4.1";
pub(super) const PBES2: &str = "1.2.840.113549.1.5.13";
pub(super) const PBMAC1: &str = "1.2.840.113549.1.5.14";

fn lookup(table: &[(&str, &'static str)], oid: &ObjectIdentifier) -> Option<&'static str> {
    let dotted = oid.to_string();
    table
        .iter()
        .find(|(known, _)| *known == dotted)
        .map(|(_, name)| *name)
}

/// The algorithm's name, or its dotted identifier.
pub(super) fn algorithm(oid: &ObjectIdentifier) -> String {
    lookup(ALGORITHMS, oid).map_or_else(|| oid.to_string(), str::to_owned)
}

/// The curve's name, or its dotted identifier.
pub(super) fn curve(oid: &ObjectIdentifier) -> String {
    lookup(CURVES, oid).map_or_else(|| oid.to_string(), str::to_owned)
}

/// A translated extended key usage, or its dotted identifier.
pub(super) fn extended_key_usage(oid: &ObjectIdentifier) -> String {
    match oid.to_string().as_str() {
        "1.3.6.1.5.5.7.3.1" => gettext("TLS server authentication"),
        "1.3.6.1.5.5.7.3.2" => gettext("TLS client authentication"),
        "1.3.6.1.5.5.7.3.3" => gettext("Code signing"),
        "1.3.6.1.5.5.7.3.4" => gettext("E-mail protection"),
        "1.3.6.1.5.5.7.3.8" => gettext("Time stamping"),
        "1.3.6.1.5.5.7.3.9" => gettext("OCSP signing"),
        "1.3.6.1.5.5.7.3.17" => gettext("IPsec IKE"),
        "1.3.6.1.4.1.311.10.3.12" => gettext("Document signing"),
        "1.3.6.1.4.1.311.20.2.2" => gettext("Smart card logon"),
        "2.5.29.37.0" => gettext("Any purpose"),
        dotted => dotted.to_owned(),
    }
}

/// "RSA 2048 bits", "EC P-256", "Ed25519" … from an algorithm identifier
/// (`SEQUENCE { OID, parameters }`) and the public key bytes (the contents
/// of the BIT STRING of a `SubjectPublicKeyInfo`, when known).
pub(super) fn key_description(algorithm: &Tlv<'_>, public_key: Option<&[u8]>) -> Option<String> {
    let oid = algorithm.child(0)?.oid()?;
    let dotted = oid.to_string();
    let parameters = algorithm.child(1);
    let text = match dotted.as_str() {
        RSA | RSA_PSS => {
            let name = if dotted == RSA { "RSA" } else { "RSA-PSS" };
            // RSAPublicKey ::= SEQUENCE { modulus INTEGER, publicExponent INTEGER }
            match public_key
                .and_then(|key| der::read_tagged(key, der::SEQUENCE))
                .and_then(|key| key.child(0))
                .and_then(|modulus| modulus.uint_bits())
            {
                Some(bits) => bits_text(name, bits),
                None => name.to_owned(),
            }
        }
        EC => match parameters.and_then(|parameters| parameters.oid()) {
            Some(curve_oid) => format!("EC {}", curve(&curve_oid)),
            None => "EC".to_owned(),
        },
        DSA => match parameters
            .and_then(|parameters| parameters.child(0))
            .and_then(|prime| prime.uint_bits())
        {
            Some(bits) => bits_text("DSA", bits),
            None => "DSA".to_owned(),
        },
        _ => self::algorithm(&oid),
    };
    Some(text)
}

/// "RSA 2048 bits".
pub(super) fn bits_text(name: &str, bits: u64) -> String {
    // Translators: a key type and size, such as "RSA 2048 bits".
    crate::i18n::ngettext("{name} {n} bit", "{name} {n} bits", bits).fill(&[("name", &name)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_known_and_unknown_identifiers() {
        let sha256 = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
        assert_eq!(algorithm(&sha256), "SHA-256");
        let unknown = ObjectIdentifier::new_unwrap("1.2.3.4");
        assert_eq!(algorithm(&unknown), "1.2.3.4");
        assert_eq!(
            curve(&ObjectIdentifier::new_unwrap("1.3.132.0.34")),
            "P-384"
        );
        assert_eq!(
            extended_key_usage(&ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.1")),
            "TLS server authentication"
        );
    }
}
