//! E-mail messages (`archive/message`): `.eml` files, the files of a Maildir and
//! messages saved by Outlook, read-only. See [`super::mail`].

use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::i18n::{Fill, ngettext};
use crate::n_;
use crate::vfs::info::FsKind;
use crate::vfs::{CancelToken, ReadSeek};
use crate::{Location, VfsError};

use super::mail::body::PartReader;
use super::mail::compound::{self, Compound, SharedCopy};
use super::mail::names::{self, MessageName, UniqueNames};
use super::mail::stored::Storage;
use super::mail::{Part, PartKind, header, mime, outlook};
use super::tar_format::Bounded;
use super::{
    ArchiveFormat, ArchiveInput, HEAD_BYTES, IndexBuilder, Member, OpenContext, Probe, Suffixes,
};

/// Shown for a message that Dovecot stored encrypted.
const ENCRYPTED_MESSAGE: &str = n_!(
    "The mail server stored this message encrypted (Dovecot, mail_crypt); only the server can read it"
);

const NO_MESSAGE: &str = n_!("this file is not an e-mail message");

/// E-mail messages.
#[derive(Clone, Copy, Debug)]
pub struct MessageFormat;

/// What reading a member needs, by [`Member::offset`].
enum Source {
    /// Made from the header.
    Text(Arc<[u8]>),
    Part(Part),
}

struct State {
    storage: Storage,
    sources: Vec<Source>,
}

/// What reading a member of a message of Outlook needs.
struct OutlookState {
    layout: Arc<compound::Layout>,
    /// The file, where it cannot be read at any place itself.
    copy: Option<SharedCopy>,
    contents: Vec<outlook::Content>,
}

/// The line of `omitted.txt` about `count` parts.
fn omitted_note(count: u64) -> String {
    let note = ngettext(
        "{count} part of this message is not shown: the message has too many parts, or too many inside each other.",
        "{count} parts of this message are not shown: the message has too many parts, or too many inside each other.",
        count,
    )
    .fill(&[("count", &count)]);
    format!("{note}\n")
}

/// Lists the message of Outlook in `reader`.
fn index_outlook(
    mut reader: Box<dyn ReadSeek + Send>,
    builder: &mut IndexBuilder<'_>,
) -> Result<(), VfsError> {
    let copy = match builder.location() {
        Location::Local(_) => None,
        Location::Archive { .. } | Location::Remote { .. } | Location::Virtual { .. } => {
            let copy = SharedCopy::of(&mut *reader, SharedCopy::MAX, builder.cancel())
                .map_err(|error| builder.parse_error(error))?
                .ok_or_else(|| builder.invalid(crate::n_!("it is too large")))?;
            Some(copy)
        }
    };
    if let Some(copy) = &copy {
        reader = Box::new(copy.clone());
    }
    let mut file =
        Compound::open(reader, builder.cancel()).map_err(|error| builder.parse_error(error))?;
    let layout = file.layout.clone();
    if layout.cut {
        return Err(builder.invalid(crate::n_!("archive tree limit exceeded")));
    }
    let message = outlook::Message::read(&mut file)
        .map_err(|error| builder.parse_error(error))?
        .ok_or_else(|| builder.invalid(NO_MESSAGE))?;
    let mut items = message.items;
    let mut note = String::new();
    if message.omitted > 0 {
        note = omitted_note(message.omitted);
    }
    for link in message.links {
        note.push_str(&link);
        note.push('\n');
    }
    if !note.is_empty() {
        items.insert(
            1,
            outlook::Item {
                name: names::OMITTED.to_owned(),
                size: note.len() as u64,
                content: outlook::Content::Bytes(note.into_bytes().into()),
            },
        );
    }
    let archive_size = builder.archive_size();
    let mut unique = UniqueNames::default();
    let mut contents = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let member = Member {
            modified: message.modified,
            offset: index as u64,
            ..Member::file(item.size)
        };
        builder.add(unique.add(&item.name).as_bytes(), member, archive_size)?;
        contents.push(item.content);
    }
    builder.set_state(Arc::new(OutlookState {
        layout,
        copy,
        contents,
    }));
    Ok(())
}

impl OutlookState {
    fn open(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        cancel: &CancelToken,
    ) -> io::Result<Box<dyn Read + Send>> {
        let content = usize::try_from(member.offset)
            .ok()
            .and_then(|index| self.contents.get(index))
            .ok_or(io::ErrorKind::NotFound)?;
        let reader = match &self.copy {
            Some(copy) => Box::new(copy.clone()),
            None => reader_of(input)?,
        };
        let file = Compound::with_layout(reader, self.layout.clone(), cancel)?;
        let reader = outlook::open_whole(file, content)?;
        if content.is_whole(&self.layout) {
            return Ok(reader);
        }
        // Before the last byte: nobody reads on after as many as were listed.
        let Some(before) = member.size.checked_sub(1) else {
            return Err(missing_end());
        };
        Ok(Box::new(reader.take(before).chain(MissingEnd)))
    }
}

/// The end of a member whose own end is not in the file: an error, so that nobody takes
/// what was read for all of it.
struct MissingEnd;

impl Read for MissingEnd {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(missing_end())
    }
}

fn missing_end() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::i18n::gettext(
            "a part of this message is missing: the file is damaged or was cut off",
        ),
    )
}

/// Whether a file called `name` that starts with `head` may be a message saved by
/// Outlook, whose text [`outlook_text`] gives.
#[must_use]
pub fn may_be_outlook_message(name: &str, head: &[u8]) -> bool {
    MessageName::of(name) == Some(MessageName::Outlook) && head.starts_with(&compound::MAGIC)
}

/// The header and the text (the web page where there is no other) of the message saved
/// by Outlook in `reader`, in UTF-8; `None` when it is another file.
///
/// # Errors
///
/// `reader` cannot be read, or `cancel` was set.
pub fn outlook_text(
    reader: Box<dyn ReadSeek + Send>,
    cancel: &CancelToken,
) -> io::Result<Option<impl Read + use<>>> {
    match outlook::text(reader, cancel) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(None),
        text => text,
    }
}

fn reader_of(input: ArchiveInput<'_>) -> io::Result<Box<dyn super::ReadSeek + Send>> {
    input
        .into_reader()
        .ok_or_else(|| io::Error::other("messages are read through a reader"))
}

impl ArchiveFormat for MessageFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/message")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("E-mail message"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".eml"])
    }

    /// Also the names of messages in a Maildir that no other file has.
    fn matches_name(&self, name: &str) -> bool {
        MessageName::of(name) == Some(MessageName::Message)
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.message
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut reader = reader_of(input).map_err(|error| builder.read_error(error))?;
        let mut head = Vec::new();
        (&mut reader)
            .take(HEAD_BYTES as u64)
            .read_to_end(&mut head)
            .and_then(|_| reader.rewind())
            .map_err(|error| builder.read_error(error))?;
        if head.starts_with(&compound::MAGIC) {
            return index_outlook(reader, builder);
        }
        let storage = Storage::of(&head);
        if storage == Storage::Encrypted {
            return Err(builder.invalid(ENCRYPTED_MESSAGE));
        }
        let message = Bounded {
            inner: storage
                .open(reader)
                .map_err(|error| builder.parse_error(error))?,
            remaining: builder.output_limit(),
            cancel: builder.cancel().clone(),
        };
        let mut found = mime::scan(message).map_err(|error| builder.parse_error(error))?;
        if found.header.is_empty() {
            // Only what is compressed shows this so late.
            return Err(builder.invalid(NO_MESSAGE));
        }
        let modified = header::value(&found.header, "date").and_then(|date| header::date(&date));
        // The texts first, so that they have their names whatever is attached.
        found.list.sort_by_key(|part| part.kind == PartKind::File);

        let headers = header::as_text(&found.header, found.header_cut);
        let mut members = vec![(
            names::HEADERS.to_owned(),
            Source::Text(headers.into_bytes().into()),
        )];
        if found.omitted > 0 {
            let note = omitted_note(found.omitted).into_bytes();
            members.push((names::OMITTED.to_owned(), Source::Text(note.into())));
        }
        members.extend(
            found
                .list
                .into_iter()
                .map(|part| (part.name.clone(), Source::Part(part))),
        );
        let archive_size = builder.archive_size();
        let mut unique = UniqueNames::default();
        let mut sources = Vec::with_capacity(members.len());
        for (index, (name, source)) in members.into_iter().enumerate() {
            let size = match &source {
                Source::Text(text) => text.len() as u64,
                Source::Part(part) => part.size,
            };
            let member = Member {
                modified,
                offset: index as u64,
                ..Member::file(size)
            };
            builder.add(unique.add(&name).as_bytes(), member, archive_size)?;
            sources.push(source);
        }
        builder.set_state(Arc::new(State { storage, sources }));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let outlook = context.state.and_then(|state| state.downcast_ref());
        if let Some(outlook) = outlook {
            return OutlookState::open(outlook, input, member, context.cancel);
        }
        let state = context
            .state
            .and_then(|state| state.downcast_ref::<State>())
            .ok_or_else(|| io::Error::other("the message was not listed"))?;
        let source = usize::try_from(member.offset)
            .ok()
            .and_then(|index| state.sources.get(index))
            .ok_or(io::ErrorKind::NotFound)?;
        let part = match source {
            Source::Text(text) => return Ok(Box::new(io::Cursor::new(text.clone()))),
            Source::Part(part) => part,
        };
        let mut reader = reader_of(input)?;
        if state.storage == Storage::Plain {
            reader.seek(SeekFrom::Start(part.start))?;
            return Ok(Box::new(PartReader::new(reader, part)));
        }
        // From the start each time: messages are small.
        let mut message = Bounded {
            inner: state.storage.open(reader)?,
            remaining: u64::MAX,
            cancel: context.cancel.clone(),
        };
        io::copy(&mut (&mut message).take(part.start), &mut io::sink())?;
        Ok(Box::new(PartReader::new(message, part)))
    }
}
