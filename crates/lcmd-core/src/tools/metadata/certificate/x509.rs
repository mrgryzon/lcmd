//! X.509 certificates, certificate requests and revocation lists, decoded by
//! `x509-cert` (in its lenient `Raw` profile: real files break small rules,
//! such as serial numbers longer than 20 bytes) and turned into fields.

use std::net::{Ipv4Addr, Ipv6Addr};

use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use x509_cert::certificate::{CertificateInner, Raw};
use x509_cert::crl::CertificateList;
use x509_cert::der::oid::ObjectIdentifier;
use x509_cert::der::{Decode as _, Encode as _};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages, SubjectAltName,
};
use x509_cert::name::Name;
use x509_cert::request::CertReq;
use x509_cert::time::Time;

use super::der::{self, Tlv};
use super::names;
use crate::i18n::{Fill, gettext, ngettext};
use crate::n_;
use crate::tools::metadata::{MetadataGroup, MetadataValue, clean_text};

/// Alternative names listed before "+N more".
const ALT_NAMES_SHOWN: usize = 5;

/// Readable parts of a distinguished name, in the order they are shown.
pub(super) struct NameParts {
    /// (short type such as "CN", value), most specific first.
    pub attributes: Vec<(String, String)>,
}

impl NameParts {
    pub fn of(name: &Name) -> Self {
        let der = name.to_der().unwrap_or_default();
        Self::from_der(&der)
    }

    /// Name ::= SEQUENCE OF SET OF SEQUENCE { type OID, value ANY }
    pub fn from_der(der: &[u8]) -> Self {
        let mut attributes = Vec::new();
        if let Some(name) = der::read_tagged(der, der::SEQUENCE) {
            for set in name.children() {
                for pair in set.children() {
                    let (Some(oid), Some(value)) =
                        (pair.child(0).and_then(|oid| oid.oid()), pair.child(1))
                    else {
                        continue;
                    };
                    attributes.push((short_type(&oid), string_value(&value)));
                }
            }
        }
        // Shown most specific first, as RFC 4514 writes names.
        attributes.reverse();
        Self { attributes }
    }

    pub fn get(&self, short: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(kind, _)| kind == short)
            .map(|(_, value)| value.as_str())
    }

    /// "CN=…, O=…, C=…".
    pub fn full(&self) -> String {
        self.attributes
            .iter()
            .map(|(kind, value)| format!("{kind}={value}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The common name and organisation: "Example CA (Example Org)", or
    /// whichever exists, else the whole name.
    pub fn short(&self) -> String {
        match (self.get("CN"), self.get("O")) {
            (Some(cn), Some(o)) if cn != o => format!("{cn} ({o})"),
            (Some(cn), _) => cn.to_owned(),
            (None, Some(o)) => o.to_owned(),
            (None, None) => self.full(),
        }
    }
}

fn short_type(oid: &ObjectIdentifier) -> String {
    let dotted = oid.to_string();
    let short = match dotted.as_str() {
        "2.5.4.3" => "CN",
        "2.5.4.4" => "SN",
        "2.5.4.5" => "serialNumber",
        "2.5.4.6" => "C",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.9" => "street",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "2.5.4.12" => "title",
        "2.5.4.15" => "businessCategory",
        "2.5.4.17" => "postalCode",
        "2.5.4.42" => "GN",
        "2.5.4.97" => "organizationIdentifier",
        "1.2.840.113549.1.9.1" => "emailAddress",
        "0.9.2342.19200300.100.1.1" => "UID",
        "0.9.2342.19200300.100.1.25" => "DC",
        "1.3.6.1.4.1.311.60.2.1.3" => "jurisdictionC",
        _ => return dotted,
    };
    short.to_owned()
}

/// The text of a directory string (UTF-8, printable, IA5, Teletex as
/// Latin-1, BMP as UTF-16, universal as UTF-32), cleaned for display.
fn string_value(value: &Tlv<'_>) -> String {
    let bytes = value.content;
    let text = match value.tag {
        // UTF8String, PrintableString, IA5String, VisibleString, NumericString.
        0x0C | 0x13 | 0x16 | 0x1A | 0x12 => String::from_utf8_lossy(bytes).into_owned(),
        // TeletexString: in practice Latin-1.
        0x14 => bytes.iter().map(|&byte| char::from(byte)).collect(),
        // BMPString.
        0x1E => char::decode_utf16(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair)),
        )
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect(),
        // UniversalString.
        0x1C => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|quad| {
                char::from_u32(u32::from_be_bytes(*quad)).unwrap_or(char::REPLACEMENT_CHARACTER)
            })
            .collect(),
        _ => format!("#{}", der::hex(bytes).replace(':', "")),
    };
    clean_text(&text)
}

fn unix(time: Time) -> i64 {
    i64::try_from(time.to_unix_duration().as_secs()).unwrap_or(i64::MAX)
}

/// What is shown of one certificate.
pub(super) struct CertInfo {
    pub subject: NameParts,
    pub issuer: NameParts,
    subject_der: Vec<u8>,
    issuer_der: Vec<u8>,
    pub not_before: i64,
    pub not_after: i64,
    serial: String,
    version: i64,
    signature_algorithm: String,
    public_key: Option<String>,
    alt_names: Vec<String>,
    basic_constraints: Option<(bool, Option<u8>)>,
    key_usage: Vec<String>,
    extended_key_usage: Vec<String>,
    sha256: String,
    sha1: String,
}

impl CertInfo {
    /// Decodes one DER certificate; `None` when it is not one.
    pub fn parse(der: &[u8]) -> Option<Self> {
        let cert = CertificateInner::<Raw>::from_der(der).ok()?;
        let tbs = cert.tbs_certificate();
        let validity = tbs.validity();
        let spki = der::read_tagged(der, der::SEQUENCE)
            .and_then(|cert| cert.child(0))
            .and_then(|tbs| spki_of_tbs(&tbs));
        let extensions = |oid: ObjectIdentifier| {
            tbs.extensions()
                .into_iter()
                .flatten()
                .find(|extension| extension.extn_id == oid)
                .map(|extension| extension.extn_value.as_bytes().to_vec())
        };
        let alt_names = extensions(SAN_OID)
            .and_then(|value| SubjectAltName::from_der(&value).ok())
            .map(|names| alt_names(&names.0))
            .unwrap_or_default();
        let basic_constraints = extensions(BASIC_CONSTRAINTS_OID)
            .and_then(|value| BasicConstraints::from_der(&value).ok())
            .map(|constraints| (constraints.ca, constraints.path_len_constraint));
        let key_usage = extensions(KEY_USAGE_OID)
            .and_then(|value| KeyUsage::from_der(&value).ok())
            .map(key_usages)
            .unwrap_or_default();
        let extended_key_usage = extensions(EXT_KEY_USAGE_OID)
            .and_then(|value| ExtendedKeyUsage::from_der(&value).ok())
            .map(|usage| usage.0.iter().map(names::extended_key_usage).collect())
            .unwrap_or_default();
        Some(Self {
            subject: NameParts::of(tbs.subject()),
            issuer: NameParts::of(tbs.issuer()),
            subject_der: tbs.subject().to_der().unwrap_or_default(),
            issuer_der: tbs.issuer().to_der().unwrap_or_default(),
            not_before: unix(validity.not_before),
            not_after: unix(validity.not_after),
            serial: der::hex(tbs.serial_number().as_bytes()),
            version: i64::from(tbs.version() as u8) + 1,
            signature_algorithm: names::algorithm(&cert.signature_algorithm().oid),
            public_key: spki
                .and_then(|spki| names::key_description(&spki.child(0)?, spki.child(1)?.bits())),
            alt_names,
            basic_constraints,
            key_usage,
            extended_key_usage,
            sha256: der::hex(&Sha256::digest(der)),
            sha1: der::hex(&Sha1::digest(der)),
        })
    }

    /// Issuer and subject are the same name. The signature is not verified
    /// (that would need the public key algorithms of every certificate).
    pub fn self_issued(&self) -> bool {
        !self.subject_der.is_empty() && self.subject_der == self.issuer_der
    }

    /// Whether `other` names this certificate as its issuer.
    pub fn issued(&self, other: &Self) -> bool {
        !self.subject_der.is_empty() && self.subject_der == other.issuer_der
    }

    /// The common name, or the whole subject.
    pub fn display_name(&self) -> String {
        self.subject
            .get("CN")
            .map_or_else(|| self.subject.full(), str::to_owned)
    }

    /// The group of one certificate, most important first.
    pub fn group(&self, title: String) -> MetadataGroup {
        let mut group = MetadataGroup::titled(title);
        group.description = Some(n_!(
            "Only the validity dates are checked, not the chain of trust or the signature."
        ));
        group.push(
            "certificate.status",
            n_!("Status"),
            MetadataValue::Validity {
                not_before: self.not_before,
                not_after: self.not_after,
            },
        );
        if let Some(cn) = self.subject.get("CN") {
            group.push_text("certificate.common_name", n_!("Common name"), cn);
        }
        if !self.alt_names.is_empty() {
            group.push(
                "certificate.alt_names",
                n_!("Alternative names"),
                MetadataValue::Text(alt_names_text(&self.alt_names)),
            );
        }
        group.push_text("certificate.issuer", n_!("Issued by"), &self.issuer.short());
        if self.self_issued() {
            group.push(
                "certificate.self_signed",
                n_!("Self-signed"),
                MetadataValue::Text(gettext("Yes (issuer and subject are the same)")),
            );
        }
        group.push(
            "certificate.not_before",
            n_!("Valid from"),
            MetadataValue::Timestamp(self.not_before),
        );
        group.push(
            "certificate.not_after",
            n_!("Valid until"),
            MetadataValue::Timestamp(self.not_after),
        );
        if let Some(o) = self.subject.get("O") {
            group.push_text("certificate.organization", n_!("Organization"), o);
        }
        if let Some(ou) = self.subject.get("OU") {
            group.push_text(
                "certificate.organizational_unit",
                n_!("Organizational unit"),
                ou,
            );
        }
        group.push_text("certificate.subject", n_!("Subject"), &self.subject.full());
        group.push_text(
            "certificate.issuer_name",
            n_!("Issuer"),
            &self.issuer.full(),
        );
        group.push(
            "certificate.serial",
            n_!("Serial number"),
            MetadataValue::Hex(self.serial.clone()),
        );
        if let Some(key) = &self.public_key {
            group.push_text("certificate.public_key", n_!("Public key"), key);
        }
        group.push_text(
            "certificate.signature_algorithm",
            n_!("Signature algorithm"),
            &self.signature_algorithm,
        );
        group.push(
            "certificate.authority",
            n_!("Certificate authority"),
            MetadataValue::Text(authority_text(self.basic_constraints)),
        );
        if !self.key_usage.is_empty() {
            group.push(
                "certificate.key_usage",
                n_!("Key usage"),
                MetadataValue::Text(self.key_usage.join(", ")),
            );
        }
        if !self.extended_key_usage.is_empty() {
            group.push(
                "certificate.extended_key_usage",
                n_!("Extended key usage"),
                MetadataValue::Text(self.extended_key_usage.join(", ")),
            );
        }
        group.push(
            "certificate.sha256",
            n_!("SHA-256 fingerprint"),
            MetadataValue::Hex(self.sha256.clone()),
        );
        group.push(
            "certificate.sha1",
            n_!("SHA-1 fingerprint"),
            MetadataValue::Hex(self.sha1.clone()),
        );
        group.push(
            "certificate.version",
            n_!("Version"),
            MetadataValue::Integer(self.version),
        );
        group
    }
}

const SAN_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.17");
const BASIC_CONSTRAINTS_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.19");
const KEY_USAGE_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.15");
const EXT_KEY_USAGE_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37");
const EXTENSION_REQUEST_OID: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.14");
const CRL_NUMBER_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.20");

/// The `SubjectPublicKeyInfo` of a `TBSCertificate`: the seventh element,
/// or the sixth without the optional `[0]` version.
fn spki_of_tbs<'a>(tbs: &Tlv<'a>) -> Option<Tlv<'a>> {
    let skip = usize::from(tbs.child(0)?.tag == der::CONTEXT_0);
    tbs.child(5 + skip)
}

fn alt_names(names: &[GeneralName]) -> Vec<String> {
    names
        .iter()
        .filter_map(|name| match name {
            GeneralName::DnsName(dns) => Some(dns.to_string()),
            GeneralName::Rfc822Name(mail) => Some(mail.to_string()),
            GeneralName::UniformResourceIdentifier(uri) => Some(uri.to_string()),
            GeneralName::IpAddress(ip) => {
                let bytes = ip.as_bytes();
                match bytes.len() {
                    4 => <[u8; 4]>::try_from(bytes)
                        .ok()
                        .map(|octets| Ipv4Addr::from(octets).to_string()),
                    16 => <[u8; 16]>::try_from(bytes)
                        .ok()
                        .map(|octets| Ipv6Addr::from(octets).to_string()),
                    _ => Some(der::hex(bytes)),
                }
            }
            GeneralName::DirectoryName(name) => Some(NameParts::of(name).full()),
            _ => None,
        })
        .map(|name| clean_text(&name))
        .collect()
}

/// The first few names, then "+N more".
fn alt_names_text(names: &[String]) -> String {
    let shown = names
        .iter()
        .take(ALT_NAMES_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = names.len().saturating_sub(ALT_NAMES_SHOWN);
    if more == 0 {
        return shown;
    }
    // Translators: {names} is a list of host names and addresses, {n} the
    // number of further names not listed.
    ngettext("{names}, +{n} more", "{names}, +{n} more", more as u64).fill(&[("names", &shown)])
}

fn authority_text(constraints: Option<(bool, Option<u8>)>) -> String {
    match constraints {
        Some((true, Some(length))) => {
            // Translators: a certificate authority; {n} is how many
            // intermediate authorities may follow it in a chain.
            ngettext(
                "Yes, path length up to {n}",
                "Yes, path length up to {n}",
                u64::from(length),
            )
        }
        Some((true, None)) => gettext("Yes"),
        _ => gettext("No (end entity)"),
    }
}

fn key_usages(usage: KeyUsage) -> Vec<String> {
    [
        (KeyUsages::DigitalSignature, n_!("Digital signature")),
        (KeyUsages::NonRepudiation, n_!("Non-repudiation")),
        (KeyUsages::KeyEncipherment, n_!("Key encipherment")),
        (KeyUsages::DataEncipherment, n_!("Data encipherment")),
        (KeyUsages::KeyAgreement, n_!("Key agreement")),
        (KeyUsages::KeyCertSign, n_!("Certificate signing")),
        (KeyUsages::CRLSign, n_!("CRL signing")),
        (KeyUsages::EncipherOnly, n_!("Encipher only")),
        (KeyUsages::DecipherOnly, n_!("Decipher only")),
    ]
    .into_iter()
    .filter(|(flag, _)| usage.0.contains(*flag))
    .map(|(_, label)| gettext(label))
    .collect()
}

/// The group of a certificate request (CSR).
pub(super) fn request_group(der: &[u8], title: String) -> Option<MetadataGroup> {
    let request = CertReq::from_der(der).ok()?;
    let subject = NameParts::of(&request.info.subject);
    let mut group = MetadataGroup::titled(title);
    if let Some(cn) = subject.get("CN") {
        group.push_text("request.common_name", n_!("Common name"), cn);
    }
    let alt_names: Vec<String> = request
        .info
        .attributes
        .iter()
        .filter(|attribute| attribute.oid == EXTENSION_REQUEST_OID)
        .flat_map(|attribute| attribute.values.iter())
        .filter_map(|value| value.to_der().ok())
        .filter_map(|value| Vec::<x509_cert::ext::Extension>::from_der(&value).ok())
        .flatten()
        .filter(|extension| extension.extn_id == SAN_OID)
        .filter_map(|extension| SubjectAltName::from_der(extension.extn_value.as_bytes()).ok())
        .flat_map(|names| alt_names(&names.0))
        .collect();
    if !alt_names.is_empty() {
        group.push(
            "request.alt_names",
            n_!("Alternative names"),
            MetadataValue::Text(alt_names_text(&alt_names)),
        );
    }
    group.push_text("request.subject", n_!("Subject"), &subject.full());
    let spki = request.info.public_key.to_der().ok();
    if let Some(key) = spki.as_deref().and_then(|spki| {
        let spki = der::read_tagged(spki, der::SEQUENCE)?;
        names::key_description(&spki.child(0)?, spki.child(1)?.bits())
    }) {
        group.push_text("request.public_key", n_!("Public key"), &key);
    }
    group.push_text(
        "request.signature_algorithm",
        n_!("Signature algorithm"),
        &names::algorithm(&request.algorithm.oid),
    );
    Some(group)
}

/// The group of a certificate revocation list: a summary.
pub(super) fn crl_group(der: &[u8], title: String) -> Option<MetadataGroup> {
    let crl = CertificateList::<Raw>::from_der(der).ok()?;
    let list = &crl.tbs_cert_list;
    let mut group = MetadataGroup::titled(title);
    group.push_text(
        "crl.issuer",
        n_!("Issued by"),
        &NameParts::of(&list.issuer).short(),
    );
    group.push(
        "crl.this_update",
        n_!("Updated"),
        MetadataValue::Timestamp(unix(list.this_update)),
    );
    if let Some(next) = list.next_update {
        group.push(
            "crl.next_update",
            n_!("Next update"),
            MetadataValue::Timestamp(unix(next)),
        );
    }
    let revoked = list.revoked_certificates.as_ref().map_or(0, Vec::len);
    group.push(
        "crl.revoked",
        n_!("Revoked certificates"),
        MetadataValue::Integer(i64::try_from(revoked).unwrap_or(i64::MAX)),
    );
    if let Some(number) = list
        .crl_extensions
        .iter()
        .flatten()
        .find(|extension| extension.extn_id == CRL_NUMBER_OID)
        .and_then(|extension| der::read(extension.extn_value.as_bytes()).map(|(tlv, _)| tlv))
        .map(|number| der::hex(number.content))
    {
        group.push("crl.number", n_!("CRL number"), MetadataValue::Hex(number));
    }
    group.push_text(
        "crl.signature_algorithm",
        n_!("Signature algorithm"),
        &names::algorithm(&crl.signature_algorithm.oid),
    );
    Some(group)
}
