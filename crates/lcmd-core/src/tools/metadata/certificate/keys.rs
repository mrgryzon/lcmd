//! Private and public keys: their type, size and whether they are
//! encrypted. Key material is never shown: only algorithm identifiers, curve
//! names and the bit length of a public modulus are read.

use sha2::{Digest as _, Sha256};

use super::der::{self, Tlv};
use super::names;
use crate::i18n::{Fill, gettext};
use crate::n_;
use crate::tools::metadata::{MetadataGroup, MetadataValue};

/// What is shown of a private key.
pub(super) struct PrivateKey {
    /// "RSA 2048 bits", "EC P-256", "Ed25519"; `None` when encrypted.
    pub kind: Option<String>,
    /// "PKCS#8", "PKCS#1", "SEC 1", "OpenSSH".
    pub format: &'static str,
    /// The cipher when encrypted ("AES-256-CBC"), or `Some("")` when
    /// encrypted with an unknown cipher.
    pub encryption: Option<String>,
}

impl PrivateKey {
    pub fn group(&self, title: String) -> MetadataGroup {
        let mut group = MetadataGroup::titled(title);
        group.description = Some(n_!("The key itself is not shown."));
        let kind = self.kind.clone().unwrap_or_else(|| {
            if self.encryption.is_some() {
                gettext("Unknown (encrypted)")
            } else {
                gettext("Unknown")
            }
        });
        group.push("key.type", n_!("Key type"), MetadataValue::Text(kind));
        let encrypted = match &self.encryption {
            None => gettext("No"),
            Some(cipher) if cipher.is_empty() => gettext("Yes"),
            // Translators: {cipher} is an encryption algorithm such as
            // "AES-256-CBC".
            Some(cipher) => gettext("Yes ({cipher})").fill(&[("cipher", cipher)]),
        };
        group.push(
            "key.encrypted",
            n_!("Encrypted"),
            MetadataValue::Text(encrypted),
        );
        group.push(
            "key.format",
            n_!("Format"),
            MetadataValue::Text(self.format.to_owned()),
        );
        group
    }
}

/// A PEM private key block by its label; `der` is the decoded block and
/// `dek_info` the legacy encryption header (`DEK-Info: AES-128-CBC,…`).
pub(super) fn private_key(label: &str, der: Option<&[u8]>, dek_info: Option<&str>) -> PrivateKey {
    let legacy_cipher = dek_info.map(|info| {
        info.split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(32)
            .collect::<String>()
    });
    match label {
        "PRIVATE KEY" => der.map_or(
            PrivateKey {
                kind: None,
                format: "PKCS#8",
                encryption: None,
            },
            pkcs8,
        ),
        "ENCRYPTED PRIVATE KEY" => encrypted_pkcs8(der),
        "OPENSSH PRIVATE KEY" => openssh(der),
        _ => {
            // "RSA PRIVATE KEY", "EC PRIVATE KEY", "DSA PRIVATE KEY": the
            // traditional formats, encrypted by the PEM headers.
            let algorithm = label.trim_end_matches(" PRIVATE KEY");
            let format = if algorithm == "EC" { "SEC 1" } else { "PKCS#1" };
            let kind = if legacy_cipher.is_some() {
                Some(algorithm.to_owned())
            } else {
                Some(
                    der.and_then(|der| traditional_kind(algorithm, der))
                        .unwrap_or_else(|| algorithm.to_owned()),
                )
            };
            PrivateKey {
                kind,
                format,
                encryption: legacy_cipher,
            }
        }
    }
}

/// A DER private key: PKCS#8 (plain or encrypted), else `None`.
pub(super) fn private_key_der(der: &[u8]) -> Option<PrivateKey> {
    let top = der::read_tagged(der, der::SEQUENCE)?;
    let first = top.child(0)?;
    match first.tag {
        // PrivateKeyInfo ::= SEQUENCE { version, algorithm, privateKey OCTET STRING, … }
        der::INTEGER if first.small_uint()? <= 1 && top.child(2)?.tag == der::OCTET_STRING => {
            Some(pkcs8(der))
        }
        // EncryptedPrivateKeyInfo ::= SEQUENCE { algorithm, encryptedData OCTET STRING }
        der::SEQUENCE
            if first.child(0)?.oid().is_some()
                && top.child(1)?.tag == der::OCTET_STRING
                && top.child(2).is_none() =>
        {
            Some(encrypted_pkcs8(Some(der)))
        }
        _ => None,
    }
}

fn pkcs8(der: &[u8]) -> PrivateKey {
    let kind = der::read_tagged(der, der::SEQUENCE).and_then(|info| {
        let algorithm = info.child(1)?;
        let oid = algorithm.child(0)?.oid()?.to_string();
        if oid == names::RSA || oid == names::RSA_PSS {
            // The inner RSAPrivateKey: SEQUENCE { version, modulus, … }.
            let inner = info.child(2)?.octets()?;
            let bits = der::read_tagged(&inner, der::SEQUENCE)?
                .child(1)?
                .uint_bits()?;
            let name = if oid == names::RSA { "RSA" } else { "RSA-PSS" };
            return Some(names::bits_text(name, bits));
        }
        names::key_description(&algorithm, None)
    });
    PrivateKey {
        kind,
        format: "PKCS#8",
        encryption: None,
    }
}

fn encrypted_pkcs8(der: Option<&[u8]>) -> PrivateKey {
    let cipher = der
        .and_then(|der| der::read_tagged(der, der::SEQUENCE))
        .and_then(|info| info.child(0))
        .and_then(|algorithm| encryption_name(&algorithm));
    PrivateKey {
        kind: None,
        format: "PKCS#8",
        encryption: Some(cipher.unwrap_or_default()),
    }
}

/// The cipher of a password-based encryption algorithm identifier: for
/// PBES2 the inner encryption scheme ("AES-256-CBC"), else the scheme.
pub(super) fn encryption_name(algorithm: &Tlv<'_>) -> Option<String> {
    let oid = algorithm.child(0)?.oid()?;
    if oid.to_string() == names::PBES2 {
        // PBES2-params ::= SEQUENCE { keyDerivationFunc, encryptionScheme }
        let scheme = algorithm.child(1)?.child(1)?.child(0)?.oid()?;
        return Some(names::algorithm(&scheme));
    }
    Some(names::algorithm(&oid))
}

/// RSA: the modulus size; EC: the curve; DSA: the prime size.
fn traditional_kind(algorithm: &str, der: &[u8]) -> Option<String> {
    let key = der::read_tagged(der, der::SEQUENCE)?;
    match algorithm {
        // RSAPrivateKey / DSAPrivateKey ::= SEQUENCE { version, n or p, … }
        "RSA" | "DSA" => Some(names::bits_text(algorithm, key.child(1)?.uint_bits()?)),
        // ECPrivateKey ::= SEQUENCE { version, privateKey, [0] parameters, … }
        "EC" => {
            let curve = key
                .children()
                .find(|child| child.tag == der::CONTEXT_0)?
                .child(0)?
                .oid()?;
            Some(format!("EC {}", names::curve(&curve)))
        }
        _ => None,
    }
}

/// `openssh-key-v1`: magic, cipher name, KDF name, KDF options, key count,
/// then the public key blob, whose first string is the key type.
fn openssh(der: Option<&[u8]>) -> PrivateKey {
    let parsed = der.and_then(|bytes| {
        let mut rest = bytes.strip_prefix(b"openssh-key-v1\0")?;
        let cipher = String::from_utf8_lossy(ssh_string(&mut rest)?).into_owned();
        let _kdf = ssh_string(&mut rest)?;
        let _kdf_options = ssh_string(&mut rest)?;
        rest = rest.get(4..)?;
        let mut public = ssh_string(&mut rest)?;
        let kind = String::from_utf8_lossy(ssh_string(&mut public)?).into_owned();
        Some((cipher, kind))
    });
    let (encryption, kind) = match parsed {
        Some((cipher, kind)) => (
            (cipher != "none").then(|| clean(&cipher)),
            Some(clean(&kind)),
        ),
        None => (None, None),
    };
    PrivateKey {
        kind,
        format: "OpenSSH",
        encryption,
    }
}

/// Reads one SSH wire-format string (a big-endian `u32` length, then bytes).
fn ssh_string<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = usize::try_from(u32::from_be_bytes(rest.get(..4)?.try_into().ok()?)).ok()?;
    let value = rest.get(4..4_usize.checked_add(len)?)?;
    *rest = &rest[4 + len..];
    Some(value)
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_graphic)
        .take(64)
        .collect()
}

/// The group of a public key: a `SubjectPublicKeyInfo` ("PUBLIC KEY") or a
/// PKCS#1 `RSAPublicKey` ("RSA PUBLIC KEY").
pub(super) fn public_key_group(label: &str, der: &[u8], title: String) -> Option<MetadataGroup> {
    let key = der::read_tagged(der, der::SEQUENCE)?;
    let (kind, format) = if label == "RSA PUBLIC KEY" {
        (
            names::bits_text("RSA", key.child(0)?.uint_bits()?),
            "PKCS#1",
        )
    } else {
        (
            names::key_description(&key.child(0)?, key.child(1)?.bits())?,
            "SubjectPublicKeyInfo",
        )
    };
    let mut group = MetadataGroup::titled(title);
    group.push(
        "public_key.type",
        n_!("Key type"),
        MetadataValue::Text(kind),
    );
    group.push(
        "public_key.format",
        n_!("Format"),
        MetadataValue::Text(format.to_owned()),
    );
    group.push(
        "public_key.sha256",
        n_!("SHA-256 fingerprint"),
        MetadataValue::Hex(der::hex(&Sha256::digest(der))),
    );
    Some(group)
}
