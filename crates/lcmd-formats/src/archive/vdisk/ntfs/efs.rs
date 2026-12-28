//! The `$EFS` stream of files encrypted with Windows' Encrypting File System
//! (a `$LOGGED_UTILITY_STREAM` attribute named `$EFS`): who the file is
//! encrypted for, and the file encryption key encrypted for each of them.
//! The keys and ciphers themselves are in
//! [`crate::archive::vdisk::crypt::efs`], whose documentation names the
//! sources.
//!
//! Layout (all numbers little-endian; every offset is checked to lie inside
//! the stream, and inside its field for what a field holds):
//!
//! - header (0x4C bytes): the length of the stream (u32), state, version and
//!   `CryptoAPI` version (u32 each, not checked), three 16-byte digests (not
//!   checked: readers do not), the offsets of the data decryption field
//!   (DDF) array and of the data recovery field (DRF) array (u32 each, 0:
//!   none), 4 reserved bytes;
//! - array: the number of fields (u32), then the fields one after the
//!   other, each starting with its length;
//! - field: its length (u32), the offset of its credential (u32), the size
//!   and offset of the encrypted key (u32 each), 4 reserved bytes; offsets
//!   from the start of the field;
//! - credential: its length (u32), the offset of the user's SID (u32), its
//!   type (u32: 3 is a certificate thumbprint; other types name a `CryptoAPI`
//!   key container and cannot be matched to a certificate), the size and
//!   offset of the thumbprint header (u32 each), 8 reserved bytes; offsets
//!   from the start of the credential;
//! - thumbprint header: the offset and size of the thumbprint (u32 each,
//!   20 bytes: SHA-1), the offsets of the container name, the provider name
//!   and the user name (u32 each, 0: none; UTF-16, NUL-terminated); offsets
//!   from the start of the thumbprint header.
use std::sync::Arc;

use super::utf16;
use crate::archive::vdisk::crypt::efs::{Certificates, Fek, FekError};

/// The name of the attribute (a `$LOGGED_UTILITY_STREAM`).
pub(crate) const EFS_NAME: &str = "$EFS";
/// The largest `$EFS` stream read.
pub(crate) const MAX_EFS: u64 = 256 * 1024;
/// The most fields of each array.
const MAX_FIELDS: u32 = 256;
/// The most characters of a user name kept.
const MAX_USER: usize = 256;
/// The most fields tried with a certificate for one file.
const MAX_TRIES: usize = 4;
/// The header length.
const HEADER: usize = 0x4C;
/// The credential type of a certificate thumbprint.
const THUMBPRINT_CREDENTIAL: u32 = 3;
/// The size of a SHA-1 thumbprint.
const THUMBPRINT: usize = 20;

/// The damage of an `$EFS` stream (a message id).
pub(crate) const DAMAGED: &str =
    crate::n_!("the key lists of an NTFS encrypted (EFS) file are damaged");

/// One user (or recovery agent) a file is encrypted for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Field {
    /// A data recovery field (a recovery agent), else a data decryption
    /// field (a user).
    pub recovery: bool,
    /// The SHA-1 thumbprint of the certificate, when the field names one.
    pub thumbprint: Option<[u8; THUMBPRINT]>,
    /// The user's name as the field gives it, if any.
    pub user: Option<String>,
    /// The file encryption key encrypted for this certificate (as stored:
    /// byte-reversed).
    pub key: Vec<u8>,
}

fn le32(bytes: &[u8], at: usize) -> Result<u32, &'static str> {
    at.checked_add(4)
        .and_then(|end| bytes.get(at..end))
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or(DAMAGED)
}

fn offset(bytes: &[u8], at: usize) -> Result<usize, &'static str> {
    usize::try_from(le32(bytes, at)?).map_err(|_| DAMAGED)
}

/// The slice of `bytes` at `at` of `len` bytes.
fn slice(bytes: &[u8], at: usize, len: usize) -> Result<&[u8], &'static str> {
    at.checked_add(len)
        .and_then(|end| bytes.get(at..end))
        .ok_or(DAMAGED)
}

/// The NUL-terminated UTF-16 text at `at` of `bytes` (to its end at most).
fn text(bytes: &[u8], at: usize) -> Result<String, &'static str> {
    let rest = bytes.get(at..).ok_or(DAMAGED)?;
    let units = rest.as_chunks::<2>().0;
    let end = units
        .iter()
        .position(|unit| *unit == [0, 0])
        .unwrap_or(units.len());
    let text = utf16(rest.get(..end * 2).ok_or(DAMAGED)?);
    Ok(text
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_USER)
        .collect())
}

/// The fields of the `$EFS` stream `stream`: the data decryption fields,
/// then the data recovery fields.
pub(crate) fn parse(stream: &[u8]) -> Result<Vec<Field>, &'static str> {
    if stream.len() < HEADER {
        return Err(DAMAGED);
    }
    let length = offset(stream, 0)?;
    if length < HEADER || length > stream.len() {
        return Err(DAMAGED);
    }
    let stream = &stream[..length];
    let arrays = [
        (offset(stream, 0x40)?, false),
        (offset(stream, 0x44)?, true),
    ];
    if arrays.iter().all(|&(at, _)| at == 0) {
        return Err(DAMAGED);
    }
    let mut fields = Vec::new();
    for (at, recovery) in arrays {
        if at == 0 {
            continue;
        }
        if at < HEADER {
            return Err(DAMAGED);
        }
        let count = le32(stream, at)?;
        if count > MAX_FIELDS {
            return Err(DAMAGED);
        }
        let mut next = at + 4;
        for _ in 0..count {
            let len = offset(stream, next)?;
            if len < 20 {
                return Err(DAMAGED);
            }
            let bytes = slice(stream, next, len)?;
            fields.push(field(bytes, recovery)?);
            next += len;
        }
    }
    Ok(fields)
}

/// The field `bytes` (exactly its length).
fn field(bytes: &[u8], recovery: bool) -> Result<Field, &'static str> {
    let key_size = offset(bytes, 8)?;
    let key = slice(bytes, offset(bytes, 12)?, key_size)?.to_vec();
    let credential_at = offset(bytes, 4)?;
    let credential = bytes.get(credential_at..).ok_or(DAMAGED)?;
    let credential_len = offset(credential, 0)?;
    let credential = credential.get(..credential_len).ok_or(DAMAGED)?;
    let mut found = Field {
        recovery,
        thumbprint: None,
        user: None,
        key,
    };
    if le32(credential, 8)? != THUMBPRINT_CREDENTIAL {
        return Ok(found);
    }
    let header_size = offset(credential, 12)?;
    let header = slice(credential, offset(credential, 16)?, header_size)?;
    if header.len() < 20 {
        return Err(DAMAGED);
    }
    let thumbprint_size = offset(header, 4)?;
    let thumbprint = slice(header, offset(header, 0)?, thumbprint_size)?;
    // A thumbprint of another size cannot be a certificate's SHA-1 (ntfs-3g
    // skips such fields too).
    if let Ok(thumbprint) = <[u8; THUMBPRINT]>::try_from(thumbprint) {
        found.thumbprint = Some(thumbprint);
    }
    let user_at = offset(header, 16)?;
    if user_at != 0 {
        found.user = Some(text(header, user_at)?).filter(|user| !user.is_empty());
    }
    Ok(found)
}

/// What opening an encrypted file found.
#[derive(Debug)]
pub(crate) enum Unwrapped {
    /// A certificate of `certificates` decrypted the key.
    Key(Arc<Fek>),
    /// No certificate given fits: the users (not the recovery agents) the
    /// file is encrypted for.
    Missing(Vec<String>),
    /// The key is for an algorithm lcmd does not decrypt (its id).
    Unsupported(u32),
}

/// The file key of the file whose `$EFS` fields are `fields`, unwrapped
/// with a certificate of `certificates` (users' fields first, then the
/// recovery agents'), or who it is encrypted for.
pub(crate) fn unwrap(
    fields: &[Field],
    certificates: Option<&Certificates>,
) -> Result<Unwrapped, &'static str> {
    let mut damaged = false;
    if let Some(certificates) = certificates {
        let mut tries = 0;
        for field in fields {
            let Some(certificate) = field
                .thumbprint
                .and_then(|thumbprint| certificates.find(&thumbprint))
            else {
                continue;
            };
            // One field per certificate is the rule: a stream that names a
            // certificate many times costs no more than a few RSA
            // decryptions.
            tries += 1;
            if tries > MAX_TRIES {
                break;
            }
            match certificates.unwrap_key(&certificate, &field.key) {
                Ok(fek) => return Ok(Unwrapped::Key(fek)),
                Err(FekError::Unsupported(id)) => return Ok(Unwrapped::Unsupported(id)),
                // The thumbprint fits but not the key: damage (or another
                // field fits).
                Err(FekError::Damaged) => damaged = true,
            }
        }
    }
    if damaged {
        return Err(crate::archive::vdisk::crypt::efs::DAMAGED_EFS);
    }
    let mut users: Vec<String> = Vec::new();
    for field in fields.iter().filter(|field| !field.recovery) {
        if let Some(user) = &field.user
            && !users.contains(user)
            && users.len() < 8
        {
            users.push(user.clone());
        }
    }
    Ok(Unwrapped::Missing(users))
}

#[cfg(test)]
#[path = "efs_tests.rs"]
mod tests;
