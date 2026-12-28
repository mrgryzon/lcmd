//! Certificates and keys: X.509 certificates (PEM, DER, bundles and chains),
//! PKCS#7 certificate bundles (`.p7b`, PEM or DER), PKCS#12 (`.p12`,
//! `.pfx`, without the password), certificate requests, revocation lists
//! (a summary) and private or public keys (type, size and whether they are
//! encrypted: key material is never shown).
//!
//! Each certificate gets a group, the leaf first (then its issuers, then the
//! others in file order), whose first row is its status at "now" (see
//! [`ValidityStatus`]): only the validity dates are checked, not the chain,
//! trust or signature. "Self-signed" means issuer and subject are the same
//! name; the signature is not verified, which would need a public key
//! implementation for every algorithm. A file with many certificates (a CA
//! bundle) shows the first [`MAX_DETAILED`] in full and the rest as one row
//! each; at most [`MAX_CERTIFICATES`] are read. A "Certificate file" group
//! at the end says the format and what the file holds.
//!
//! Limits: at most [`MAX_FILE_BYTES`] are read, at most [`MAX_BLOCKS`] PEM
//! blocks are decoded, and the BER walker of PKCS#7 and PKCS#12 (`der`)
//! bounds its nesting.

mod containers;
mod der;
mod keys;
mod names;
mod pem;
mod x509;

use std::io::Read;

use x509::CertInfo;

use super::{
    Metadata, MetadataGroup, MetadataKind, MetadataLimits, MetadataValue, ValueTone, read_capped,
};
use crate::i18n::{Fill, gettext, ngettext};
use crate::n_;

/// A certificate that expires within this many days is shown as a warning.
pub(super) const EXPIRY_WARNING_DAYS: i64 = 30;
/// Bytes of a certificate file read (a big CA bundle is about 250 KiB).
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Certificates read from one file.
const MAX_CERTIFICATES: usize = 100;
/// Certificates shown with all their fields; the others get one row each.
const MAX_DETAILED: usize = 10;
/// PEM blocks decoded from one file.
const MAX_BLOCKS: usize = 200;

const SECONDS_PER_DAY: i64 = 86_400;

/// File name extensions of certificate and key files: with one, a file is
/// searched for PEM blocks even when its first bytes do not show one.
const EXTENSIONS: &[&str] = &[
    "pem",
    "crt",
    "cer",
    "der",
    "ca-bundle",
    "key",
    "csr",
    "req",
    "crl",
    "p7b",
    "p7c",
    "p12",
    "pfx",
];

/// Whether the file looks like a certificate or key file: a PEM block at the
/// start, a DER certificate, PKCS#7 or PKCS#12 structure, or a certificate
/// file name extension (then [`extract`] decides, and a file without
/// anything readable falls back to text).
pub(super) fn detect(header: &[u8], extension: &str) -> bool {
    is_pem_text(header, "")
        || looks_like_x509(header)
        || containers::looks_like_pkcs7(header)
        || containers::looks_like_pkcs12(header)
        || EXTENSIONS.contains(&extension)
}

/// Whether `sample` starts with a PEM block, or has one and a certificate
/// file name extension (a preamble such as OpenSSL's "Bag Attributes").
pub(super) fn is_pem_text(sample: &[u8], extension: &str) -> bool {
    let text = sample.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(sample);
    let start = text
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(text.len());
    text[start..].starts_with(b"-----BEGIN ")
        || (EXTENSIONS.contains(&extension) && pem::has_begin(sample))
}

/// `Certificate ::= SEQUENCE { TBSCertificate ::= SEQUENCE { [0] version …`,
/// or for version 1 `INTEGER serial, SEQUENCE algorithm …`.
fn looks_like_x509(header: &[u8]) -> bool {
    let Some((der::SEQUENCE, outer, _)) = der::header(header) else {
        return false;
    };
    let Some(tbs) = header.get(outer..) else {
        return false;
    };
    let Some((der::SEQUENCE, inner, _)) = der::header(tbs) else {
        return false;
    };
    let Some(fields) = tbs.get(inner..) else {
        return false;
    };
    if fields.starts_with(&[der::CONTEXT_0, 0x03, der::INTEGER, 0x01]) {
        return true;
    }
    let Some((der::INTEGER, serial_header, serial_len)) = der::header(fields) else {
        return false;
    };
    let Some(algorithm) = serial_header
        .checked_add(serial_len)
        .and_then(|end| fields.get(end..))
    else {
        return false;
    };
    matches!(der::header(algorithm), Some((der::SEQUENCE, 2, _)))
        && algorithm.get(2) == Some(&der::OID)
}

/// A certificate's validity at some moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ValidityStatus {
    /// Valid for at least [`EXPIRY_WARNING_DAYS`] more days.
    Valid,
    /// Valid, but expires in `days` whole days (0: within a day).
    ExpiresSoon { days: i64 },
    /// Expired at `on`, `days` whole days ago.
    Expired { on: i64, days: i64 },
    /// Valid from `from` on.
    NotYetValid { from: i64 },
}

/// The status of a certificate valid from `not_before` to `not_after` (both
/// included) at `now`; all in seconds since the Unix epoch.
pub(super) fn validity_status(not_before: i64, not_after: i64, now: i64) -> ValidityStatus {
    if now < not_before {
        ValidityStatus::NotYetValid { from: not_before }
    } else if now > not_after {
        ValidityStatus::Expired {
            on: not_after,
            days: now.saturating_sub(not_after) / SECONDS_PER_DAY,
        }
    } else {
        let days = not_after.saturating_sub(now) / SECONDS_PER_DAY;
        if days < EXPIRY_WARNING_DAYS {
            ValidityStatus::ExpiresSoon { days }
        } else {
            ValidityStatus::Valid
        }
    }
}

impl ValidityStatus {
    /// The status as one line; `format_utc` formats a date.
    pub fn text(self, format_utc: &dyn Fn(i64) -> String) -> String {
        match self {
            Self::Valid => gettext("Valid"),
            Self::ExpiresSoon { days: 0 } => gettext("Valid, expires in less than a day"),
            Self::ExpiresSoon { days } => ngettext(
                "Valid, expires in {n} day",
                "Valid, expires in {n} days",
                days.unsigned_abs(),
            ),
            // Translators: {date} is when the certificate expired.
            Self::Expired { on, days: 0 } => gettext("Expired on {date} (less than a day ago)")
                .fill(&[("date", &format_utc(on))]),
            // Translators: {date} is when the certificate expired, {n} how
            // many days ago that was.
            Self::Expired { on, days } => ngettext(
                "Expired on {date} ({n} day ago)",
                "Expired on {date} ({n} days ago)",
                days.unsigned_abs(),
            )
            .fill(&[("date", &format_utc(on))]),
            // Translators: {date} is when the certificate becomes valid.
            Self::NotYetValid { from } => {
                gettext("Not valid yet (valid from {date})").fill(&[("date", &format_utc(from))])
            }
        }
    }

    pub fn tone(self) -> ValueTone {
        match self {
            Self::Valid => ValueTone::Good,
            Self::ExpiresSoon { .. } | Self::NotYetValid { .. } => ValueTone::Warning,
            Self::Expired { .. } => ValueTone::Error,
        }
    }
}

/// What a file held besides certificates, in file order.
enum Other {
    Request(Vec<u8>),
    Crl(Vec<u8>),
    PrivateKey(keys::PrivateKey),
    PublicKey(String, Vec<u8>),
}

/// The format line of the "Certificate file" group.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Pem,
    Der,
    Pkcs7,
    Pkcs12,
}

#[derive(Default)]
struct Found {
    certificates: Vec<CertInfo>,
    /// Certificates beyond [`MAX_CERTIFICATES`].
    skipped: usize,
    others: Vec<Other>,
    /// Blocks or structures of a known kind that could not be decoded.
    unreadable: usize,
    /// Labels of PEM blocks of other kinds (parameters …).
    other_labels: Vec<String>,
    /// More blocks than [`MAX_BLOCKS`], or more bytes than were read.
    truncated: bool,
    pkcs7: bool,
    pkcs12: Option<containers::Pkcs12>,
}

impl Found {
    fn add_certificate(&mut self, der: &[u8]) {
        if self.certificates.len() >= MAX_CERTIFICATES {
            self.skipped += 1;
            return;
        }
        // An OpenSSL "TRUSTED CERTIFICATE" has trust settings after the
        // certificate: only the first element is the certificate.
        let raw = der::read(der).map_or(der, |(tlv, _)| tlv.raw);
        match CertInfo::parse(raw) {
            Some(info) => self.certificates.push(info),
            None => self.unreadable += 1,
        }
    }

    fn add_pkcs7(&mut self, der: &[u8]) -> bool {
        let Some(bundle) = containers::pkcs7(der) else {
            return false;
        };
        self.pkcs7 = true;
        for cert in bundle.certificates {
            self.add_certificate(cert);
        }
        self.others
            .extend(bundle.crls.into_iter().map(|crl| Other::Crl(crl.to_vec())));
        true
    }

    fn add_pem(&mut self, block: &pem::Block) {
        let label = block.label.as_str();
        let Some(der) = block.der.as_deref() else {
            // Damaged Base64 or no END line.
            if label.ends_with("PRIVATE KEY") {
                self.others.push(Other::PrivateKey(keys::private_key(
                    label,
                    None,
                    block.header("DEK-Info"),
                )));
            } else {
                self.unreadable += 1;
            }
            return;
        };
        match label {
            "CERTIFICATE" | "X509 CERTIFICATE" | "TRUSTED CERTIFICATE" => {
                self.add_certificate(der);
            }
            "PKCS7" | "PKCS #7 SIGNED DATA" | "CMS" => {
                if !self.add_pkcs7(der) {
                    self.unreadable += 1;
                }
            }
            "X509 CRL" => self.others.push(Other::Crl(der.to_vec())),
            "CERTIFICATE REQUEST" | "NEW CERTIFICATE REQUEST" => {
                self.others.push(Other::Request(der.to_vec()));
            }
            "PUBLIC KEY" | "RSA PUBLIC KEY" => {
                self.others
                    .push(Other::PublicKey(label.to_owned(), der.to_vec()));
            }
            _ if label.ends_with("PRIVATE KEY") => {
                self.others.push(Other::PrivateKey(keys::private_key(
                    label,
                    Some(der),
                    block.header("DEK-Info"),
                )));
            }
            _ => {
                if !self.other_labels.iter().any(|known| known == label) {
                    self.other_labels.push(label.to_owned());
                }
            }
        }
    }

    /// A DER file: PKCS#12, PKCS#7, a certificate, a CRL, a request, a
    /// private or a public key. `None` when it is none of these.
    fn add_der(&mut self, der: &[u8]) -> Option<Format> {
        if let Some(pfx) = containers::pkcs12(der, MAX_CERTIFICATES) {
            for cert in &pfx.certificates {
                self.add_certificate(cert);
            }
            self.pkcs12 = Some(pfx);
            return Some(Format::Pkcs12);
        }
        if self.add_pkcs7(der) {
            return Some(Format::Pkcs7);
        }
        // One element; trailing bytes are ignored.
        let (element, _) = der::read(der)?;
        let raw = element.raw;
        if let Some(info) = CertInfo::parse(raw) {
            self.certificates.push(info);
        } else if x509::crl_group(raw, String::new()).is_some() {
            self.others.push(Other::Crl(raw.to_vec()));
        } else if x509::request_group(raw, String::new()).is_some() {
            self.others.push(Other::Request(raw.to_vec()));
        } else if let Some(key) = keys::private_key_der(raw) {
            self.others.push(Other::PrivateKey(key));
        } else if keys::public_key_group("PUBLIC KEY", raw, String::new()).is_some() {
            self.others
                .push(Other::PublicKey("PUBLIC KEY".to_owned(), raw.to_vec()));
        } else {
            return None;
        }
        Some(Format::Der)
    }
}

/// Describes a certificate or key file; `None` when it holds nothing of the
/// kind (the caller then treats it as text).
pub(super) fn extract(source: &mut impl Read, limits: &MetadataLimits) -> Option<Metadata> {
    let max = limits.max_read_bytes.min(MAX_FILE_BYTES);
    let mut bytes = read_capped(source, max.saturating_add(1)).ok()?;
    let mut found = Found::default();
    if bytes.len() as u64 > max {
        bytes.truncate(usize::try_from(max).unwrap_or(usize::MAX));
        found.truncated = true;
    }
    let format = if pem::has_begin(&bytes) {
        let (blocks, more) = pem::blocks(&bytes, MAX_BLOCKS);
        if blocks.is_empty() {
            return None;
        }
        found.truncated |= more;
        for block in blocks {
            found.add_pem(&block);
        }
        if found.pkcs7 && found.others.is_empty() {
            Format::Pkcs7
        } else {
            Format::Pem
        }
    } else if bytes.first() == Some(&der::SEQUENCE) {
        found.add_der(&bytes)?
    } else {
        return None;
    };
    Some(assemble(found, format))
}

/// Orders the certificates: the leaf (one that issued none of the others)
/// first, then its issuers as far as they are in the file, then the rest in
/// file order.
fn leaf_first(certificates: Vec<CertInfo>) -> Vec<CertInfo> {
    let leaf = (0..certificates.len()).find(|&index| {
        !certificates
            .iter()
            .enumerate()
            .any(|(other, cert)| other != index && certificates[index].issued(cert))
    });
    let Some(leaf) = leaf else {
        return certificates;
    };
    let mut rest: Vec<Option<CertInfo>> = certificates.into_iter().map(Some).collect();
    let mut ordered = Vec::with_capacity(rest.len());
    let mut next = rest[leaf].take();
    while let Some(cert) = next {
        next = if cert.self_issued() {
            None
        } else {
            rest.iter()
                .position(|candidate| {
                    candidate
                        .as_ref()
                        .is_some_and(|issuer| issuer.issued(&cert))
                })
                .and_then(|index| rest[index].take())
        };
        ordered.push(cert);
    }
    ordered.extend(rest.into_iter().flatten());
    ordered
}

fn numbered(single: &str, index: usize, count: usize) -> String {
    if count == 1 {
        single.to_owned()
    } else {
        // Translators: a group title such as "Certificate 2 of 3"; {kind} is
        // "Certificate", "Private key" …
        gettext("{kind} {index} of {count}").fill(&[
            ("kind", &single),
            ("index", &(index + 1)),
            ("count", &count),
        ])
    }
}

#[allow(clippy::too_many_lines)] // One group after the other, in display order.
fn assemble(found: Found, format: Format) -> Metadata {
    let mut metadata = Metadata {
        kind: MetadataKind::Certificate,
        groups: Vec::new(),
    };
    let certificates = leaf_first(found.certificates);
    let count = certificates.len();
    let certificate_title = gettext("Certificate");
    for (index, cert) in certificates.iter().enumerate().take(MAX_DETAILED) {
        metadata.push_group(cert.group(numbered(&certificate_title, index, count)));
    }
    if count > MAX_DETAILED {
        let mut more = MetadataGroup::new(n_!("More certificates"));
        for (index, cert) in certificates.iter().enumerate().skip(MAX_DETAILED) {
            more.push_row(
                format!("certificate.more.{}", index + 1),
                cert.display_name(),
                MetadataValue::Validity {
                    not_before: cert.not_before,
                    not_after: cert.not_after,
                },
            );
        }
        metadata.push_group(more);
    }

    let mut kinds = [0_usize; 4];
    for other in &found.others {
        kinds[kind_index(other)] += 1;
    }
    let mut seen = [0_usize; 4];
    for other in &found.others {
        let kind = kind_index(other);
        let single = match other {
            Other::Request(_) => gettext("Certificate request"),
            Other::Crl(_) => gettext("Revocation list"),
            Other::PrivateKey(_) => gettext("Private key"),
            Other::PublicKey(..) => gettext("Public key"),
        };
        let title = numbered(&single, seen[kind], kinds[kind]);
        seen[kind] += 1;
        let group = match other {
            Other::Request(der) => x509::request_group(der, title),
            Other::Crl(der) => x509::crl_group(der, title),
            Other::PrivateKey(key) => Some(key.group(title)),
            Other::PublicKey(label, der) => keys::public_key_group(label, der, title),
        };
        if let Some(group) = group {
            metadata.push_group(group);
        }
    }
    let unreadable = found.unreadable
        + found
            .others
            .iter()
            .filter(|other| match other {
                Other::Request(der) => x509::request_group(der, String::new()).is_none(),
                Other::Crl(der) => x509::crl_group(der, String::new()).is_none(),
                Other::PublicKey(label, der) => {
                    keys::public_key_group(label, der, String::new()).is_none()
                }
                Other::PrivateKey(_) => false,
            })
            .count();

    let mut file = MetadataGroup::new(n_!("Certificate file"));
    let format_name = match format {
        Format::Pem => "PEM",
        Format::Der => "DER",
        Format::Pkcs7 => "PKCS#7",
        Format::Pkcs12 => "PKCS#12",
    };
    file.push(
        "certificate_file.format",
        n_!("Format"),
        MetadataValue::Text(format_name.to_owned()),
    );
    let total = count + found.skipped;
    if total > 0 || matches!(format, Format::Pkcs7 | Format::Pkcs12) {
        file.push(
            "certificate_file.certificates",
            n_!("Certificates"),
            MetadataValue::Integer(i64::try_from(total).unwrap_or(i64::MAX)),
        );
    }
    if let Some(pfx) = &found.pkcs12 {
        pkcs12_rows(&mut file, pfx);
    }
    if unreadable > 0 {
        file.push(
            "certificate_file.unreadable",
            n_!("Unreadable parts"),
            MetadataValue::Integer(i64::try_from(unreadable).unwrap_or(i64::MAX)),
        );
    }
    if !found.other_labels.is_empty() {
        file.push(
            "certificate_file.other",
            n_!("Other contents"),
            MetadataValue::Text(found.other_labels.join(", ")),
        );
    }
    if found.skipped > 0 || found.truncated {
        file.push(
            "certificate_file.truncated",
            n_!("Note"),
            MetadataValue::Text(
                // Translators: {n} is the number of certificates read from a big file.
                ngettext(
                    "The file is large: only the first part of it was read, at most {n} certificate.",
                    "The file is large: only the first part of it was read, at most {n} certificates.",
                    MAX_CERTIFICATES as u64,
                ),
            ),
        );
    }
    metadata.push_group(file);
    metadata
}

fn kind_index(other: &Other) -> usize {
    match other {
        Other::Request(_) => 0,
        Other::Crl(_) => 1,
        Other::PrivateKey(_) => 2,
        Other::PublicKey(..) => 3,
    }
}

fn pkcs12_rows(file: &mut MetadataGroup, pfx: &containers::Pkcs12) {
    if let Some(mac) = &pfx.mac {
        let text = match pfx.mac_iterations {
            // Translators: {algorithm} is a hash such as "SHA-256", {n} the
            // number of password hashing rounds.
            Some(rounds) => ngettext(
                "{algorithm}, {n} iteration",
                "{algorithm}, {n} iterations",
                rounds,
            )
            .fill(&[("algorithm", mac)]),
            None => mac.clone(),
        };
        file.push(
            "pkcs12.mac",
            n_!("Integrity check"),
            MetadataValue::Text(text),
        );
    } else {
        file.push(
            "pkcs12.mac",
            n_!("Integrity check"),
            MetadataValue::Text(gettext("None")),
        );
    }
    let encrypted = |count: usize, cipher: &Option<String>| match (count, cipher) {
        (0, _) => gettext("No"),
        // Translators: {cipher} is an encryption algorithm such as "AES-256-CBC".
        (_, Some(cipher)) => gettext("Yes ({cipher})").fill(&[("cipher", cipher)]),
        (_, None) => gettext("Yes"),
    };
    file.push(
        "pkcs12.encrypted_certificates",
        n_!("Encrypted certificates"),
        MetadataValue::Text(encrypted(pfx.encrypted_sections, &pfx.section_cipher)),
    );
    let keys = pfx.shrouded_keys + pfx.plain_keys;
    file.push(
        "pkcs12.private_keys",
        n_!("Private keys"),
        MetadataValue::Integer(i64::try_from(keys).unwrap_or(i64::MAX)),
    );
    if keys > 0 {
        let text = if pfx.plain_keys == 0 {
            encrypted(pfx.shrouded_keys, &pfx.key_cipher)
        } else if pfx.shrouded_keys == 0 {
            gettext("No")
        } else {
            gettext("Some of them")
        };
        file.push(
            "pkcs12.keys_encrypted",
            n_!("Encrypted keys"),
            MetadataValue::Text(text),
        );
    }
    if pfx.encrypted_sections > 0 {
        file.push(
            "pkcs12.password",
            n_!("Note"),
            MetadataValue::Text(gettext(
                "The encrypted parts need the password and are not shown.",
            )),
        );
    }
}

#[cfg(test)]
mod tests;
