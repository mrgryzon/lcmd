//! PDF: only the version from the header. Page count and title would need a
//! real parser (cross-reference streams, compressed object streams), so they
//! are left out.

use super::{Metadata, MetadataGroup, MetadataKind, MetadataValue};
use crate::n_;

pub(super) fn extract(header: &[u8]) -> Metadata {
    let mut document = MetadataGroup::new(n_!("Document"));
    document.push(
        "document.format",
        n_!("Format"),
        MetadataValue::Text("PDF".to_owned()),
    );
    let version: String = header
        .get(5..)
        .unwrap_or_default()
        .iter()
        .take_while(|byte| byte.is_ascii_digit() || **byte == b'.')
        .take(8)
        .map(|&byte| char::from(byte))
        .collect();
    if !version.is_empty() {
        document.push(
            "document.version",
            n_!("PDF version"),
            MetadataValue::Text(version),
        );
    }
    Metadata {
        kind: MetadataKind::Document,
        groups: vec![document],
    }
}
