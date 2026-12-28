//! Throwaway self-signed certificates, made at test time.

use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

pub struct Certificate {
    pub der: Vec<u8>,
    pkcs8: Vec<u8>,
}

/// One DER element.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let content = parts.concat();
    let mut out = vec![tag];
    match content.len() {
        len @ 0..=127 => out.push(len as u8),
        len @ 128..=255 => out.extend([0x81, len as u8]),
        len => out.extend([0x82, (len >> 8) as u8, len as u8]),
    }
    out.extend(content);
    out
}

const SEQUENCE: u8 = 0x30;
/// ecdsa-with-SHA256
const SIGNATURE: &[u8] = &[0x06, 8, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 4, 3, 2];
/// id-ecPublicKey, prime256v1
const EC_KEY: &[u8] = &[0x06, 7, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1];
const P256: &[u8] = &[0x06, 8, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7];
const COMMON_NAME: &[u8] = &[0x06, 3, 0x55, 4, 3];
const ALTERNATIVE_NAMES: &[u8] = &[0x06, 3, 0x55, 0x1D, 0x11];

impl Certificate {
    /// For 127.0.0.1 and `localhost`, valid from 2020 to 2049.
    pub fn new(name: &str) -> Self {
        Self::valid(name, "200101000000Z", "491231235959Z")
    }

    /// Valid between two UTC times (`YYMMDDhhmmssZ`).
    pub fn valid(name: &str, from: &str, to: &str) -> Self {
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random)
            .unwrap()
            .as_ref()
            .to_vec();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8, &random).unwrap();
        let algorithm = der(SEQUENCE, &[SIGNATURE]);
        let subject = der(
            SEQUENCE,
            &[&der(
                0x31,
                &[&der(
                    SEQUENCE,
                    &[COMMON_NAME, &der(0x0C, &[name.as_bytes()])],
                )],
            )],
        );
        let validity = der(
            SEQUENCE,
            &[&der(0x17, &[from.as_bytes()]), &der(0x17, &[to.as_bytes()])],
        );
        let public = der(
            SEQUENCE,
            &[
                &der(SEQUENCE, &[EC_KEY, P256]),
                &der(0x03, &[&[0], key.public_key().as_ref()]),
            ],
        );
        let names = der(
            SEQUENCE,
            &[&der(0x82, &[b"localhost"]), &der(0x87, &[&[127, 0, 0, 1]])],
        );
        let extensions = der(
            0xA3,
            &[&der(
                SEQUENCE,
                &[&der(SEQUENCE, &[ALTERNATIVE_NAMES, &der(0x04, &[&names])])],
            )],
        );
        let mut serial = [0; 8];
        ring::rand::SecureRandom::fill(&random, &mut serial).unwrap();
        serial[0] = serial[0] & 0x7F | 1;
        let to_sign = der(
            SEQUENCE,
            &[
                &der(0xA0, &[&der(0x02, &[&[2]])]),
                &der(0x02, &[&serial]),
                &algorithm,
                &subject,
                &validity,
                &subject,
                &public,
                &extensions,
            ],
        );
        let signature = key.sign(&random, &to_sign).unwrap();
        let der = der(
            SEQUENCE,
            &[
                &to_sign,
                &algorithm,
                &der(0x03, &[&[0], signature.as_ref()]),
            ],
        );
        Self { der, pkcs8 }
    }

    pub fn chain(&self) -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(self.der.clone())]
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.pkcs8.clone()).into()
    }

    /// Certificate and key as PEM, as servers read them.
    pub fn pem(&self) -> (String, String) {
        (
            pem("CERTIFICATE", &self.der),
            pem("PRIVATE KEY", &self.pkcs8),
        )
    }
}

fn pem(label: &str, der: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = Vec::new();
    for group in der.chunks(3) {
        let bits = group
            .iter()
            .chain(&[0, 0])
            .take(3)
            .fold(0_u32, |bits, byte| bits << 8 | u32::from(*byte));
        for index in 0..4 {
            text.push(if index <= group.len() {
                DIGITS[(bits >> (18 - 6 * index) & 63) as usize]
            } else {
                b'='
            });
        }
    }
    let lines: Vec<_> = text
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}
