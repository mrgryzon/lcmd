//! E-mail messages as folders of their parts (`archive/message`,
//! [`super::MessageFormat`]): the shared parts, which know nothing of how a
//! message is stored, the reader for messages as they are sent (RFC 5322, MIME),
//! and the one for messages saved by Outlook.
//!
//! - [`names`]: which files are messages, by name and content, and safe names for
//!   what is inside;
//! - [`header`]: header fields as text, and the time in them;
//! - [`text`]: texts out of any character set into UTF-8, also inside HTML;
//! - [`body`]: the contents of one part, decoded in pieces;
//! - [`mime`]: finds the parts of a message in one pass over it;
//! - [`stored`]: how a mail server stores a message (compressed, encrypted);
//! - [`summary`]: only sender, subject and date, from the start of the file;
//! - [`mailbox`]: finds the messages of a mailbox in one file (mbox), which
//!   [`super::MailboxFormat`] lists;
//! - [`outlook`]: finds the same parts in a file of Outlook, with [`compound`] (the
//!   file system in it), [`rtf`] (its texts in RTF) and [`rebuild`] (an attached
//!   message as a file of its own).
//!
//! A message is written by a stranger. Nothing is kept of it but the headers and,
//! for each part, where it lies ([`Part`]); the contents are decoded while they are
//! read. The first pass decodes each part once to know its size, so listing takes
//! time in proportion to the file and reading a part never gives another size than
//! was listed. Every limit is below; what is left out is named in `omitted.txt`.

pub(super) mod body;
pub(super) mod compound;
pub(super) mod header;
pub(super) mod mailbox;
pub(super) mod mime;
pub(super) mod names;
pub(super) mod outlook;
mod rebuild;
mod rtf;
pub(super) mod stored;
pub(super) mod summary;
pub(super) mod text;

#[cfg(test)]
mod mailbox_tests;
#[cfg(test)]
mod outlook_tests;
#[cfg(test)]
mod summary_tests;
#[cfg(test)]
mod tests;

use body::Transfer;

/// Multiparts inside each other that are followed. Attached messages do not count:
/// each opens as an archive of its own.
pub(super) const MAX_DEPTH: usize = 20;
/// The most parts listed.
pub(super) const MAX_PARTS: usize = 1000;
/// The most bytes read of one header; the rest of it is ignored.
pub(super) const MAX_HEADER: usize = 256 * 1024;

/// What a part is, which decides how it is named and read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PartKind {
    /// The text of the message.
    Text,
    /// The text of the message as a web page.
    Html,
    /// Anything else, byte for byte.
    File,
}

/// One part of a message: where its encoded contents are, and how to read them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Part {
    pub kind: PartKind,
    /// A safe file name, not yet different from those of other parts.
    pub name: String,
    pub start: u64,
    pub len: u64,
    pub transfer: Transfer,
    /// The character set a text claims.
    pub charset: Option<String>,
    /// Decoded, as [`body::PartReader`] gives it.
    pub size: u64,
}

/// What is in a message.
#[derive(Debug, Default)]
pub(super) struct Parts {
    /// The header as it is stored, up to [`MAX_HEADER`].
    pub header: Vec<u8>,
    /// The header is longer than what was kept.
    pub header_cut: bool,
    pub list: Vec<Part>,
    /// Parts not listed: too deep or too many.
    pub omitted: u64,
}
