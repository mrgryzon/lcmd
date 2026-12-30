//! E-mail messages (`archive/message`): `.eml` files and the files of a Maildir,
//! read-only. See [`super::mail`].

use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::VfsError;
use crate::i18n::{Fill, ngettext};
use crate::n_;
use crate::vfs::info::FsKind;

use super::mail::body::PartReader;
use super::mail::names::{self, MessageName, UniqueNames};
use super::mail::stored::Storage;
use super::mail::{Part, PartKind, header, mime};
use super::tar_format::Bounded;
use super::{
    ArchiveFormat, ArchiveInput, HEAD_BYTES, IndexBuilder, Member, OpenContext, Probe, Suffixes,
};

/// Shown for a message that Dovecot stored encrypted.
const ENCRYPTED_MESSAGE: &str = n_!(
    "The mail server stored this message encrypted (Dovecot, mail_crypt); only the server can read it"
);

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
            return Err(builder.invalid(crate::n_!("this file is not an e-mail message")));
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
            let note = ngettext(
                "{count} part of this message is not shown: the message has too many parts, or too many inside each other.",
                "{count} parts of this message are not shown: the message has too many parts, or too many inside each other.",
                found.omitted,
            )
            .fill(&[("count", &found.omitted)]);
            let note = format!("{note}\n").into_bytes();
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
