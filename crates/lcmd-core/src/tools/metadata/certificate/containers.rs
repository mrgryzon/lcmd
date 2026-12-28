//! PKCS#7 (`SignedData`, as in `.p7b` certificate bundles) and PKCS#12
//! (`.p12`, `.pfx`). For PKCS#12 only what is readable without the password:
//! the integrity (MAC) algorithm, which parts are encrypted, and the
//! certificates of unencrypted bags. Keys are counted, never decoded.

use super::der::{self, Tlv};
use super::keys;
use super::names;

const DATA: &str = "1.2.840.113549.1.7.1";
const SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
const ENVELOPED_DATA: &str = "1.2.840.113549.1.7.3";
const ENCRYPTED_DATA: &str = "1.2.840.113549.1.7.6";
const KEY_BAG: &str = "1.2.840.113549.1.12.10.1.1";
const SHROUDED_KEY_BAG: &str = "1.2.840.113549.1.12.10.1.2";
const CERT_BAG: &str = "1.2.840.113549.1.12.10.1.3";
const CRL_BAG: &str = "1.2.840.113549.1.12.10.1.4";
const SECRET_BAG: &str = "1.2.840.113549.1.12.10.1.5";
const SAFE_CONTENTS_BAG: &str = "1.2.840.113549.1.12.10.1.6";
const X509_CERTIFICATE: &str = "1.2.840.113549.1.9.22.1";

/// Nested `SafeContents` bags followed.
const MAX_BAG_NESTING: usize = 4;

fn oid_of(tlv: &Tlv<'_>) -> Option<String> {
    tlv.oid().map(|oid| oid.to_string())
}

/// Whether `header` starts like a PKCS#7 `ContentInfo` with `SignedData`.
pub(super) fn looks_like_pkcs7(header: &[u8]) -> bool {
    let Some((der::SEQUENCE, outer, _)) = der::header(header) else {
        return false;
    };
    // OID 1.2.840.113549.1.7.2
    header.get(outer..).is_some_and(|rest| {
        rest.starts_with(&[
            0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02,
        ])
    })
}

/// Whether `header` starts like a PKCS#12 `PFX`: version 3, then a
/// `ContentInfo` of type data or signed data.
pub(super) fn looks_like_pkcs12(header: &[u8]) -> bool {
    let Some((der::SEQUENCE, outer, _)) = der::header(header) else {
        return false;
    };
    let Some(rest) = header.get(outer..) else {
        return false;
    };
    if !rest.starts_with(&[0x02, 0x01, 0x03]) {
        return false;
    }
    let Some((der::SEQUENCE, inner, _)) = rest.get(3..).and_then(der::header) else {
        return false;
    };
    rest.get(3 + inner..).is_some_and(|oid| {
        oid.starts_with(&[0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07])
    })
}

/// The certificates and CRLs of a PKCS#7 `SignedData`.
pub(super) struct Pkcs7<'a> {
    pub certificates: Vec<&'a [u8]>,
    pub crls: Vec<&'a [u8]>,
    pub signers: usize,
}

pub(super) fn pkcs7(der: &[u8]) -> Option<Pkcs7<'_>> {
    let info = der::read_tagged(der, der::SEQUENCE)?;
    if oid_of(&info.child(0)?)? != SIGNED_DATA {
        return None;
    }
    let signed = info
        .child(1)
        .filter(|content| content.tag == der::CONTEXT_0)?
        .child(0)?;
    if signed.tag != der::SEQUENCE {
        return None;
    }
    let mut found = Pkcs7 {
        certificates: Vec::new(),
        crls: Vec::new(),
        signers: 0,
    };
    for (index, part) in signed.children().enumerate() {
        match part.tag {
            der::CONTEXT_0 => found.certificates.extend(
                part.children()
                    .filter(|cert| cert.tag == der::SEQUENCE)
                    .map(|cert| cert.raw),
            ),
            0xA1 => found.crls.extend(part.children().map(|crl| crl.raw)),
            der::SET if index > 2 => found.signers = part.children().count(),
            _ => {}
        }
    }
    Some(found)
}

/// What a PKCS#12 file shows without its password.
#[derive(Default)]
pub(super) struct Pkcs12 {
    /// The MAC's hash ("SHA-256"), and its iteration count.
    pub mac: Option<String>,
    pub mac_iterations: Option<u64>,
    /// Certificates of unencrypted bags (DER).
    pub certificates: Vec<Vec<u8>>,
    /// Encrypted sections (encrypted or enveloped data), with the cipher of
    /// the first.
    pub encrypted_sections: usize,
    pub section_cipher: Option<String>,
    /// Private keys: shrouded (encrypted, with the cipher of the first) and
    /// plain.
    pub shrouded_keys: usize,
    pub key_cipher: Option<String>,
    pub plain_keys: usize,
    pub crls: usize,
    pub secrets: usize,
}

pub(super) fn pkcs12(der: &[u8], max_certificates: usize) -> Option<Pkcs12> {
    let pfx = der::read_tagged(der, der::SEQUENCE)?;
    if pfx.child(0)?.small_uint()? != 3 {
        return None;
    }
    let auth_safe = pfx.child(1)?;
    let mut found = Pkcs12::default();
    if let Some(mac_data) = pfx.child(2) {
        // MacData ::= SEQUENCE { mac DigestInfo, macSalt, iterations }
        let algorithm = mac_data.child(0).and_then(|info| info.child(0));
        found.mac = algorithm.as_ref().and_then(mac_name);
        found.mac_iterations = mac_data.child(2).and_then(|count| count.small_uint());
    }
    let kind = oid_of(&auth_safe.child(0)?)?;
    if kind != DATA {
        // Public-key integrity mode (signed data): nothing more is readable
        // here.
        found.encrypted_sections = usize::from(kind == SIGNED_DATA);
        return Some(found);
    }
    let octets = auth_safe
        .child(1)
        .filter(|content| content.tag == der::CONTEXT_0)?
        .child(0)?
        .octets()?;
    let sections = der::read_tagged(&octets, der::SEQUENCE)?;
    for section in sections.children() {
        let Some(kind) = section.child(0).as_ref().and_then(oid_of) else {
            continue;
        };
        let content = section
            .child(1)
            .filter(|content| content.tag == der::CONTEXT_0)
            .and_then(|content| content.child(0));
        match kind.as_str() {
            DATA => {
                if let Some(bags) = content.and_then(|content| content.octets()) {
                    read_bags(&bags, &mut found, max_certificates, 0);
                }
            }
            ENCRYPTED_DATA | ENVELOPED_DATA => {
                found.encrypted_sections += 1;
                if found.section_cipher.is_none() && kind == ENCRYPTED_DATA {
                    // EncryptedData ::= SEQUENCE { version, EncryptedContentInfo
                    // ::= SEQUENCE { contentType, algorithm, [0] content } }
                    found.section_cipher = content
                        .and_then(|data| data.child(1))
                        .and_then(|info| info.child(1))
                        .and_then(|algorithm| keys::encryption_name(&algorithm));
                }
            }
            _ => {}
        }
    }
    Some(found)
}

fn mac_name(algorithm: &Tlv<'_>) -> Option<String> {
    let oid = algorithm.child(0)?.oid()?;
    if oid.to_string() == names::PBMAC1 {
        // PBMAC1-params ::= SEQUENCE { keyDerivationFunc, messageAuthScheme }
        if let Some(scheme) = algorithm
            .child(1)
            .and_then(|params| params.child(1))
            .and_then(|scheme| scheme.child(0))
            .and_then(|scheme| scheme.oid())
        {
            return Some(format!("PBMAC1, {}", names::algorithm(&scheme)));
        }
    }
    Some(names::algorithm(&oid))
}

/// `SafeContents ::= SEQUENCE OF SafeBag`, where
/// `SafeBag ::= SEQUENCE { bagId OID, bagValue [0] EXPLICIT ANY, bagAttributes SET OPTIONAL }`.
fn read_bags(contents: &[u8], found: &mut Pkcs12, max_certificates: usize, nesting: usize) {
    let Some(bags) = der::read_tagged(contents, der::SEQUENCE) else {
        return;
    };
    for bag in bags.children() {
        let Some(kind) = bag.child(0).as_ref().and_then(oid_of) else {
            continue;
        };
        let value = bag
            .child(1)
            .filter(|value| value.tag == der::CONTEXT_0)
            .and_then(|value| value.child(0));
        match kind.as_str() {
            KEY_BAG => found.plain_keys += 1,
            SHROUDED_KEY_BAG => {
                found.shrouded_keys += 1;
                if found.key_cipher.is_none() {
                    found.key_cipher = value
                        .and_then(|info| info.child(0))
                        .and_then(|algorithm| keys::encryption_name(&algorithm));
                }
            }
            CERT_BAG => {
                // CertBag ::= SEQUENCE { certId OID, certValue [0] EXPLICIT OCTET STRING }
                let Some(cert_bag) = value else { continue };
                if cert_bag.child(0).as_ref().and_then(oid_of).as_deref() != Some(X509_CERTIFICATE)
                {
                    continue;
                }
                if found.certificates.len() < max_certificates
                    && let Some(cert) = cert_bag
                        .child(1)
                        .filter(|value| value.tag == der::CONTEXT_0)
                        .and_then(|value| value.child(0))
                        .and_then(|octets| octets.octets())
                {
                    found.certificates.push(cert.into_owned());
                }
            }
            CRL_BAG => found.crls += 1,
            SECRET_BAG => found.secrets += 1,
            SAFE_CONTENTS_BAG if nesting < MAX_BAG_NESTING => {
                if let Some(inner) = value {
                    read_bags(inner.raw, found, max_certificates, nesting + 1);
                }
            }
            _ => {}
        }
    }
}
