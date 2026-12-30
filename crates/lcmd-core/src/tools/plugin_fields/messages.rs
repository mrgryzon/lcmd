//! The built-in fields of e-mail messages, `mail.sender`, `mail.subject` and
//! `mail.date`: kept and read like the fields of plugins, but lcmd reads them
//! itself. Their keys cannot be those of a plugin, which start with `plugin.`.
//!
//! Read are local files, also in administrator mode, and files on servers; not
//! members of archives.

use std::io;
use std::sync::Arc;

use super::{FieldType, FieldValue, FileKey, open_regular};
use crate::i18n::{gettext, pgettext};
use crate::vfs::archive::{may_be_message, message_fields};
use crate::vfs::{ReadSeek, VfsRegistry};
use crate::{CancelToken, Entry, EntryKind, Location};

/// What the keys of the fields of messages start with.
pub const PREFIX: &str = "mail.";
pub const SENDER: &str = "mail.sender";
pub const SUBJECT: &str = "mail.subject";
pub const DATE: &str = "mail.date";

/// The ids under which the values of a file are kept, which are the keys without
/// [`PREFIX`].
pub(super) const FIELDS: [&str; 3] = ["sender", "subject", "date"];
/// The provider of these values. Those of plugins have a dot in their id.
pub(super) const PROVIDER: &str = "mail";

/// Whether `key` is one of the fields of messages.
#[must_use]
pub fn is_message_key(key: &str) -> bool {
    field_id(key).is_some()
}

pub(super) fn field_id(key: &str) -> Option<&'static str> {
    let id = key.strip_prefix(PREFIX)?;
    FIELDS.iter().find(|field| **field == id).copied()
}

/// The translated name and the type of the field `key`.
pub(crate) fn label(key: &str) -> Option<(String, FieldType)> {
    Some(match key {
        // Translators: a column with who sent an e-mail message.
        SENDER => (pgettext("column header", "Sender"), FieldType::Text),
        // Translators: a column with the subject of an e-mail message.
        SUBJECT => (pgettext("column header", "Subject"), FieldType::Text),
        // Translators: a column with when an e-mail message was sent.
        DATE => (pgettext("column header", "Message date"), FieldType::Date),
        _ => return None,
    })
}

/// The name of the group of these fields.
pub(super) fn group_name() -> String {
    // Translators: what the fields "Sender", "Subject" and "Message date" belong to.
    gettext("E-mail messages")
}

/// The name of the folder `location` is in.
fn folder_name(location: &Location) -> Option<&str> {
    match location {
        Location::Local(path) => path.parent()?.file_name()?.to_str(),
        // `cur` and `new` are written the same in every address.
        Location::Remote { uri } => uri.trim_end_matches('/').rsplit('/').nth(1),
        Location::Archive { .. } | Location::Virtual { .. } => None,
    }
}

/// Whether the fields of `entry` are read: a file that may be a message by its
/// name, on this computer or on a server. Nothing is opened.
#[must_use]
pub(super) fn applies(entry: &Entry) -> bool {
    let kind = matches!(
        (&entry.location, &entry.kind),
        (
            Location::Local(_),
            EntryKind::File | EntryKind::Symlink { .. }
        ) | (Location::Remote { .. }, EntryKind::File)
    );
    kind && !entry.is_dir_like()
        && !entry.needs_recall()
        && may_be_message(&entry.name.to_string_lossy(), folder_name(&entry.location))
}

/// What the values of `entry` are kept under. The flags at the end of a name in a
/// Maildir (`:2,S`) change while the message stays as it is, so they are left
/// out: a message marked as read is not read again.
pub(super) fn file_key(entry: &Entry) -> FileKey {
    let mut key = FileKey::of(entry);
    let Some(name) = entry.name.to_str() else {
        return key;
    };
    let in_maildir = name.split_once('.').is_some_and(|(seconds, _)| {
        (9..=11).contains(&seconds.len()) && seconds.bytes().all(|b| b.is_ascii_digit())
    });
    let Some((unique, flags)) = name.rsplit_once("2,").filter(|_| in_maildir) else {
        return key;
    };
    let Some(unique) = unique.strip_suffix([':', ';', '!']) else {
        return key;
    };
    if !flags.bytes().all(|b| b.is_ascii_alphabetic()) {
        return key;
    }
    match &mut key.location {
        Location::Local(path) => path.set_file_name(unique),
        Location::Remote { uri } => {
            if let Some(end) = uri.rfind('/') {
                uri.truncate(end + 1);
                uri.push_str(unique);
            }
        }
        Location::Archive { .. } | Location::Virtual { .. } => {}
    }
    key
}

/// A local file through `files`, or on its own without one.
fn open(
    location: &Location,
    files: Option<&Arc<VfsRegistry>>,
    cancel: &CancelToken,
) -> io::Result<Box<dyn ReadSeek + Send>> {
    if let Location::Local(path) = location {
        // Not a FIFO or device that took the place of the file. What cannot be
        // looked at may still be read with administrator rights.
        if std::fs::metadata(path).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    match (files, location) {
        (Some(files), _) => files
            .resolve(location)
            .open_read_with_cancel(location, cancel)
            .map_err(io::Error::other),
        (None, Location::Local(path)) => Ok(Box::new(open_regular(path)?)),
        (None, _) => Err(io::ErrorKind::Unsupported.into()),
    }
}

/// Reads the message of `entry`: a value or none for each of [`FIELDS`].
pub(super) fn read(
    entry: &Entry,
    files: Option<&Arc<VfsRegistry>>,
    cancel: &CancelToken,
) -> io::Result<Vec<(String, Option<FieldValue>)>> {
    let name = entry.name.to_string_lossy();
    let found = message_fields(
        &name,
        folder_name(&entry.location),
        open(&entry.location, files, cancel)?,
        cancel,
    )?
    .unwrap_or_default();
    let text = |text: Option<String>| text.map(|text| FieldValue::Text(text.into()));
    Ok(FIELDS
        .map(str::to_owned)
        .into_iter()
        .zip([
            text(found.sender),
            text(found.subject),
            found.date.map(FieldValue::Date),
        ])
        .collect())
}
