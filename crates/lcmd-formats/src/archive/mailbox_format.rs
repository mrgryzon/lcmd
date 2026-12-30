//! Mailboxes in one file (`archive/mbox`) as folders of messages, read-only. See
//! [`super::mail::mailbox`].

use std::borrow::Cow;
use std::io::{self, Read, SeekFrom};

use crate::VfsError;
use crate::i18n::{Fill, ngettext};
use crate::n_;
use crate::vfs::ReadSeek;
use crate::vfs::info::FsKind;

use super::mail::mailbox::{MAX_MESSAGES, Messages};
use super::mail::names::{self, UniqueNames};
use super::{ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes};

/// Mailboxes in one file: those of a mail server (`/var/mail/ann`), of Thunderbird, and
/// exported ones (`.mbox`).
#[derive(Clone, Copy, Debug)]
pub struct MailboxFormat;

fn reader_of(input: ArchiveInput<'_>) -> io::Result<Box<dyn ReadSeek + Send>> {
    input
        .into_reader()
        .ok_or_else(|| io::Error::other("mailboxes are read through a reader"))
}

/// The text of `omitted.txt` about `count` messages.
fn omitted_note(count: u64) -> String {
    let note = ngettext(
        "{count} message of this mailbox is not shown: the mailbox has too many messages.",
        "{count} messages of this mailbox are not shown: the mailbox has too many messages.",
        count,
    )
    .fill(&[("count", &count)]);
    format!("{note}\n")
}

impl ArchiveFormat for MailboxFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/mbox")
    }

    fn label(&self) -> Cow<'static, str> {
        // Translators: a file that holds many e-mail messages.
        Cow::Borrowed(n_!("Mailbox"))
    }

    /// None: other files have the names of mailboxes, too, so the content decides.
    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.mailbox
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let reader = reader_of(input).map_err(|error| builder.read_error(error))?;
        let size = builder.archive_size();
        // One less than the settings allow, for the note.
        let limit = MAX_MESSAGES.min(builder.config().max_entries.saturating_sub(1));
        let mut messages = Messages::new(reader, size, builder.cancel().clone());
        let mut unique = UniqueNames::default();
        let mut listed = 0;
        let mut omitted = 0_u64;
        while let Some(message) = messages
            .next()
            .map_err(|error| builder.parse_error(error))?
        {
            if listed == limit {
                messages.named = false;
                omitted += 1;
                continue;
            }
            listed += 1;
            let member = Member {
                modified: message.time,
                offset: message.start,
                ..Member::file(message.len)
            };
            builder.add(unique.add(&message.name).as_bytes(), member, size)?;
        }
        if omitted > 0 {
            let note = omitted_note(omitted);
            let member = Member::file(note.len() as u64);
            // Where no message starts: the first is after a separator.
            builder.add(names::OMITTED.as_bytes(), member, size)?;
            builder.set_state(std::sync::Arc::new(note));
        }
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        if member.offset == 0 {
            let note = context
                .state
                .and_then(|state| state.downcast_ref::<String>())
                .ok_or(io::ErrorKind::NotFound)?;
            return Ok(Box::new(io::Cursor::new(note.clone().into_bytes())));
        }
        let mut reader = reader_of(input)?;
        reader.seek(SeekFrom::Start(member.offset))?;
        Ok(Box::new(reader.take(member.size)))
    }
}
