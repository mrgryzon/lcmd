//! Messages saved by Outlook (`.msg`, `.oft`; MS-OXMSG): a compound file whose streams
//! are the MAPI properties of the message, with a storage for each recipient and each
//! attachment.
//!
//! [`Message::read`] finds the same parts as in a message as it is sent, each with the
//! size that reading it gives: texts are decoded once to count them, attachments are the
//! streams that [`super::compound`] measured. An attached message is stored as a storage
//! and given as a file of its own ([`super::rebuild`]).

use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::body::PartReader;
use super::compound::{
    Compound, Cursor, EntryKind, File, Layout, ROOT, StreamReader, u32_at, u64_at,
};
use super::rebuild::Plan;
use super::rtf::{self, Decompressor, RtfReader, Wraps};
use super::summary::mailbox;
use super::{MAX_HEADER, MAX_PARTS, PartKind, header, names};
use crate::charset::Charset;
use crate::i18n::{Fill, gettext};
use crate::time::civil_from_days;

/// The stream with the properties of fixed size, in every storage of a message.
pub(super) const PROPERTIES: &str = "__properties_version1.0";
/// The storage with the names of named properties.
pub(super) const NAMES: &str = "__nameid_version1.0";
const RECIPIENT: &str = "__recip_version1.0_#";
const ATTACHMENT: &str = "__attach_version1.0_#";

/// The most bytes read of a name, an address or a subject.
const MAX_STRING: usize = 64 * 1024;
/// The most bytes read of the properties of one storage: 65536 properties.
const MAX_PROPERTIES: usize = 1 << 20;

/// Property types.
const INTEGER: u16 = 0x0003;
const OBJECT: u16 = 0x000D;
const STRING_8: u16 = 0x001E;
const STRING: u16 = 0x001F;
const TIME: u16 = 0x0040;
const BINARY: u16 = 0x0102;

/// Properties (MS-OXPROPS).
mod id {
    pub const SUBJECT: u16 = 0x0037;
    pub const SUBMITTED: u16 = 0x0039;
    pub const SENT_FOR_NAME: u16 = 0x0042;
    pub const SENT_FOR_ADDRESS: u16 = 0x0065;
    pub const HEADERS: u16 = 0x007D;
    pub const RECIPIENT_KIND: u16 = 0x0C15;
    pub const SENDER_NAME: u16 = 0x0C1A;
    pub const SENDER_ADDRESS: u16 = 0x0C1F;
    pub const SHOWN_BCC: u16 = 0x0E02;
    pub const SHOWN_CC: u16 = 0x0E03;
    pub const SHOWN_TO: u16 = 0x0E04;
    pub const DELIVERED: u16 = 0x0E06;
    pub const BODY: u16 = 0x1000;
    pub const RTF: u16 = 0x1009;
    pub const HTML: u16 = 0x1013;
    pub const MESSAGE_ID: u16 = 0x1035;
    pub const NAME: u16 = 0x3001;
    pub const ADDRESS: u16 = 0x3003;
    pub const CREATED: u16 = 0x3007;
    pub const DATA: u16 = 0x3701;
    pub const FILE_NAME: u16 = 0x3704;
    pub const METHOD: u16 = 0x3705;
    pub const LONG_FILE_NAME: u16 = 0x3707;
    pub const PATH: u16 = 0x3708;
    pub const LONG_PATH: u16 = 0x370D;
    pub const MEDIA_TYPE: u16 = 0x370E;
    pub const MAIL_ADDRESS: u16 = 0x39FE;
    pub const BODY_CODE_PAGE: u16 = 0x3FDE;
    pub const CODE_PAGE: u16 = 0x3FFD;
    pub const SENDER_MAIL_ADDRESS: u16 = 0x5D01;
    pub const SENT_FOR_MAIL_ADDRESS: u16 = 0x5D02;
}

/// How a member is read.
#[derive(Clone, Debug)]
pub(in crate::archive) enum Content {
    /// Made from properties.
    Bytes(Arc<[u8]>),
    /// A text in a stream.
    Text {
        cursor: Cursor,
        kind: PartKind,
        charset: Option<Charset>,
    },
    File(Cursor),
    /// The RTF in a compressed one.
    Rtf(Cursor),
    /// The web page or the text in it.
    InRtf(Cursor, PartKind),
    /// A storage as a file; `true`: a message.
    Storage(u32, bool),
}

impl Content {
    /// Whether nothing is missing at the end of what it is read from.
    pub(in crate::archive) fn is_whole(&self, layout: &Layout) -> bool {
        match self {
            Self::Bytes(_) => true,
            Self::Text { cursor, .. }
            | Self::File(cursor)
            | Self::Rtf(cursor)
            | Self::InRtf(cursor, _) => !cursor.short,
            Self::Storage(storage, message) => {
                Plan::new(layout, *storage, *message).is_some_and(|plan| plan.whole)
            }
        }
    }
}

pub(in crate::archive) struct Item {
    /// A safe file name, not yet different from the others.
    pub name: String,
    pub content: Content,
    pub size: u64,
}

/// What is in a message.
#[derive(Default)]
pub(in crate::archive) struct Message {
    pub modified: Option<SystemTime>,
    /// The header, the texts, then the attachments.
    pub items: Vec<Item>,
    /// Attachments that are not shown because there are too many.
    pub omitted: u64,
    /// Sentences about attachments that are only links.
    pub links: Vec<String>,
}

/// The properties of a storage that have a fixed size, and what is needed to read the
/// others.
struct Properties {
    storage: u32,
    fixed: Vec<u8>,
    /// Of texts with 8 bits for a character.
    charset: Charset,
}

impl Properties {
    /// `skip`: the size of the header of the stream.
    fn read(file: &mut File, storage: u32, skip: usize, charset: Charset) -> io::Result<Self> {
        let layout = file.layout.clone();
        let mut fixed = match layout.child(storage, PROPERTIES) {
            Some((index, _)) => file.contents(index, MAX_PROPERTIES)?,
            None => Vec::new(),
        };
        fixed.drain(..skip.min(fixed.len()));
        Ok(Self {
            storage,
            fixed,
            charset,
        })
    }

    /// The eight bytes of a property.
    fn fixed(&self, id: u16, kind: u16) -> Option<&[u8]> {
        let tag = u32::from(id) << 16 | u32::from(kind);
        let (properties, _) = self.fixed.as_chunks::<16>();
        properties
            .iter()
            .find(|property| u32_at(&property[..], 0) == tag)
            .map(|property| &property[8..])
    }

    fn integer(&self, id: u16) -> Option<u32> {
        Some(u32_at(self.fixed(id, INTEGER)?, 0))
    }

    fn time(&self, id: u16) -> Option<SystemTime> {
        /// Seconds from 1601 to 1970, and from 1970 to the end of the year 9999.
        const EPOCH: u64 = 11_644_473_600;
        const LAST: u64 = 253_402_300_799;
        let seconds = (u64_at(self.fixed(id, TIME)?, 0) / 10_000_000).checked_sub(EPOCH)?;
        (seconds > 0 && seconds <= LAST).then(|| UNIX_EPOCH + Duration::from_secs(seconds))
    }

    /// The stream or storage of a property.
    fn stored(&self, file: &File, id: u16, kind: u16) -> Option<u32> {
        let wanted = if kind == OBJECT {
            EntryKind::Storage
        } else {
            EntryKind::Stream
        };
        file.layout
            .child(self.storage, &format!("__substg1.0_{id:04X}{kind:04X}"))
            .filter(|(_, entry)| entry.kind == wanted)
            .map(|(index, _)| index)
    }

    /// The stream of a text that is not empty, and its character set.
    fn text(&self, file: &File, id: u16) -> Option<(u32, Charset)> {
        [
            (STRING, Charset::Known(encoding_rs::UTF_16LE)),
            (STRING_8, self.charset),
        ]
        .into_iter()
        .filter_map(|(kind, charset)| Some((self.stored(file, id, kind)?, charset)))
        .find(|&(index, _)| file.layout.entry(index).is_some_and(|entry| entry.len > 0))
    }

    /// The first `limit` bytes of a text.
    fn long_string(&self, file: &mut File, id: u16, limit: usize) -> io::Result<String> {
        let Some((index, charset)) = self.text(file, id) else {
            return Ok(String::new());
        };
        let bytes = file.contents(index, limit)?;
        let mut text = charset.decode(&bytes);
        text.truncate(text.trim_end_matches('\0').len());
        Ok(text)
    }

    /// A text on one line; empty when there is none.
    fn string(&self, file: &mut File, id: u16) -> io::Result<String> {
        let text = self.long_string(file, id, MAX_STRING)?;
        Ok(one_line(&text))
    }

    /// The first of these texts that is not empty.
    fn first_string(&self, file: &mut File, ids: &[u16]) -> io::Result<String> {
        for &id in ids {
            let text = self.string(file, id)?;
            if !text.is_empty() {
                return Ok(text);
            }
        }
        Ok(String::new())
    }

    /// The subject. Before its prefix ("Re: ") old programs put how long that is.
    fn subject(&self, file: &mut File) -> io::Result<String> {
        let text = self.long_string(file, id::SUBJECT, MAX_STRING)?;
        let mut chars = text.chars();
        let text = if chars.next() == Some('\u{1}') {
            chars.next();
            chars.as_str()
        } else {
            &text
        };
        Ok(one_line(text))
    }

    /// `Ann <ann@example.org>` from the first name and the first address that is there.
    fn person(&self, file: &mut File, name: u16, addresses: &[u16]) -> io::Result<String> {
        let name = self.string(file, name)?;
        for &id in addresses {
            let address = self.string(file, id)?;
            // Else it is a name in the directory of a company.
            if address.contains('@') {
                return Ok(if name.is_empty() || name == address {
                    address
                } else {
                    format!("{name} <{address}>")
                });
            }
        }
        Ok(name)
    }
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// `time` as in the header of a message.
fn date(time: SystemTime) -> Option<String> {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let (days, clock) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_from_days(i64::try_from(days).ok()?);
    Some(format!(
        "{}, {day} {} {year} {:02}:{:02}:{:02} +0000",
        DAYS[usize::try_from(days % 7).ok()?],
        MONTHS.get(usize::from(month).checked_sub(1)?)?,
        clock / 3600,
        clock / 60 % 60,
        clock % 60
    ))
}

/// The storages in the message whose names start with `prefix`, in their order.
fn numbered(file: &File, prefix: &str) -> Vec<u32> {
    file.layout
        .children(ROOT)
        .filter(|(_, entry)| {
            entry.kind == EntryKind::Storage
                && entry
                    .name
                    .get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
        .map(|(index, _)| index)
        .collect()
}

/// The header of a message that kept none: the fields that programs show.
fn made_header(
    file: &mut File,
    message: &Properties,
    sent: Option<SystemTime>,
) -> io::Result<String> {
    let mut text = String::new();
    let mut add = |name: &str, value: &str| {
        if !value.is_empty() {
            text.push_str(name);
            text.push_str(": ");
            text.push_str(value);
            text.push('\n');
        }
    };
    let sent_for = [id::SENT_FOR_MAIL_ADDRESS, id::SENT_FOR_ADDRESS];
    let mut from = message.person(file, id::SENT_FOR_NAME, &sent_for)?;
    if from.is_empty() {
        let sender = [id::SENDER_MAIL_ADDRESS, id::SENDER_ADDRESS];
        from = message.person(file, id::SENDER_NAME, &sender)?;
    }
    add("From", &from);
    // To, copies, blind copies.
    let mut people = [String::new(), String::new(), String::new()];
    let mut room = MAX_HEADER;
    for storage in numbered(file, RECIPIENT) {
        let recipient = Properties::read(file, storage, 8, message.charset)?;
        let addresses = [id::MAIL_ADDRESS, id::ADDRESS];
        let person = recipient.person(file, id::NAME, &addresses)?;
        // Flags are above the kind.
        let kind = recipient.integer(id::RECIPIENT_KIND).unwrap_or(1) & 0xF;
        let list = match kind {
            2 => &mut people[1],
            3 => &mut people[2],
            _ => &mut people[0],
        };
        if person.is_empty() {
            continue;
        }
        if person.len() + 2 > room {
            list.push('…');
            break;
        }
        room -= person.len() + 2;
        if !list.is_empty() {
            list.push_str(", ");
        }
        list.push_str(&person);
    }
    let shown = [id::SHOWN_TO, id::SHOWN_CC, id::SHOWN_BCC];
    for ((name, mut list), shown) in ["To", "Cc", "Bcc"].into_iter().zip(people).zip(shown) {
        if list.is_empty() {
            list = message.string(file, shown)?;
        }
        add(name, &list);
    }
    add("Subject", &message.subject(file)?);
    add("Date", &sent.and_then(date).unwrap_or_default());
    add("Message-ID", &message.string(file, id::MESSAGE_ID)?);
    Ok(text)
}

impl Message {
    /// Finds what is in the message `file`; `None` when it is another compound file.
    pub(in crate::archive) fn read(file: &mut File) -> io::Result<Option<Self>> {
        if !file.layout.has_stream(ROOT, PROPERTIES) {
            return Ok(None);
        }
        let mut message = Properties::read(file, ROOT, 32, Charset::Guess)?;
        let page = |id| message.integer(id).and_then(Charset::of_code_page);
        let body_charset = page(id::BODY_CODE_PAGE);
        if let Some(charset) = page(id::CODE_PAGE).or(body_charset) {
            message.charset = charset;
        }
        let sent = message
            .time(id::SUBMITTED)
            .or_else(|| message.time(id::DELIVERED));

        let mut found = Self::default();
        // Two bytes for a character.
        let stored = message.long_string(file, id::HEADERS, 2 * MAX_HEADER)?;
        let kept = &stored[..stored.floor_char_boundary(MAX_HEADER)];
        let mut headers = header::as_text(kept.as_bytes(), kept.len() < stored.len());
        found.modified = sent
            .or_else(|| header::value(kept.as_bytes(), "date").and_then(|date| header::date(&date)))
            .or_else(|| message.time(id::CREATED));
        if headers.is_empty() {
            headers = made_header(file, &message, sent)?;
        }
        found.items.push(Item {
            name: names::HEADERS.to_owned(),
            size: headers.len() as u64,
            content: Content::Bytes(headers.into_bytes().into()),
        });
        found.add_texts(file, &message, body_charset)?;
        found.add_attachments(file, message.charset)?;
        Ok(Some(found))
    }

    fn add(&mut self, file: &mut File, name: &str, content: Content) -> io::Result<()> {
        // Decoded once, only to know the size.
        let size = io::copy(&mut open(&mut *file, &content)?, &mut io::sink())?;
        if size > 0 {
            self.items.push(Item {
                name: name.to_owned(),
                content,
                size,
            });
        }
        Ok(())
    }

    fn add_texts(
        &mut self,
        file: &mut File,
        message: &Properties,
        body_charset: Option<Charset>,
    ) -> io::Result<()> {
        let layout = file.layout.clone();
        let plain = message.text(file, id::BODY);
        // A web page is mostly stored as bytes.
        let html = message
            .stored(file, id::HTML, BINARY)
            .filter(|&index| layout.entry(index).is_some_and(|entry| entry.len > 0))
            .map(|index| (index, body_charset))
            .or_else(|| {
                message
                    .text(file, id::HTML)
                    .map(|(index, charset)| (index, Some(charset)))
            });
        for (stored, kind, name) in [
            (
                plain.map(|(index, charset)| (index, Some(charset))),
                PartKind::Text,
                names::TEXT,
            ),
            (html, PartKind::Html, names::HTML),
        ] {
            let Some((index, charset)) = stored else {
                continue;
            };
            let Some(mut cursor) = layout.entry(index).map(Cursor::of) else {
                continue;
            };
            let wide = charset == Some(Charset::Known(encoding_rs::UTF_16LE));
            file.trim_zero(&mut cursor, if wide { 2 } else { 1 })?;
            let content = Content::Text {
                cursor,
                kind,
                charset,
            };
            self.add(file, name, content)?;
        }
        let Some(rtf) = message
            .stored(file, id::RTF, BINARY)
            .and_then(|index| layout.entry(index))
            .map(Cursor::of)
        else {
            return Ok(());
        };
        let mut head = Vec::new();
        open(&mut *file, &Content::Rtf(rtf.clone()))?
            .take(rtf::HEAD as u64)
            .read_to_end(&mut head)?;
        let wraps = Wraps::of(&head);
        if wraps == Wraps::Html {
            if html.is_none() {
                let content = Content::InRtf(rtf, PartKind::Html);
                self.add(file, names::HTML, content)?;
            }
            return Ok(());
        }
        if plain.is_none() && (wraps == Wraps::Text || html.is_none()) {
            let content = Content::InRtf(rtf.clone(), PartKind::Text);
            self.add(file, names::TEXT, content)?;
        }
        if wraps == Wraps::Nothing {
            self.add(file, names::RTF, Content::Rtf(rtf))?;
        }
        Ok(())
    }

    fn add_attachments(&mut self, file: &mut File, charset: Charset) -> io::Result<()> {
        let layout = file.layout.clone();
        let mut attachments = numbered(file, ATTACHMENT);
        self.omitted = attachments.len().saturating_sub(MAX_PARTS) as u64;
        attachments.truncate(MAX_PARTS);
        for storage in attachments {
            let attachment = Properties::read(file, storage, 8, charset)?;
            let given =
                attachment.first_string(file, &[id::LONG_FILE_NAME, id::FILE_NAME, id::NAME])?;
            let object = attachment.stored(file, id::DATA, OBJECT);
            if let Some(object) = object {
                let is_message = layout.has_stream(object, PROPERTIES);
                let Some(plan) = Plan::new(&layout, object, is_message) else {
                    self.omitted += 1;
                    continue;
                };
                let name = if is_message {
                    let inner = Properties {
                        storage: object,
                        fixed: Vec::new(),
                        charset,
                    };
                    let called = if given.is_empty() {
                        inner.subject(file)?
                    } else {
                        given
                    };
                    let suffix = names::OUTLOOK_SUFFIX;
                    if names::ends_with(&called, suffix) {
                        let (stem, suffix) = called.split_at(called.len() - suffix.len());
                        names::message_called(stem, suffix)
                    } else {
                        names::message_called(&called, suffix)
                    }
                } else {
                    names::file(&given, "")
                };
                self.items.push(Item {
                    name,
                    size: plan.size,
                    content: Content::Storage(object, is_message),
                });
                continue;
            }
            let media_type = attachment
                .string(file, id::MEDIA_TYPE)?
                .to_ascii_lowercase();
            let name = names::file(&given, &media_type);
            let data = attachment
                .stored(file, id::DATA, BINARY)
                .and_then(|index| layout.entry(index));
            if data.is_none() && matches!(attachment.integer(id::METHOD), Some(2..=4 | 7)) {
                let link = attachment.first_string(file, &[id::LONG_PATH, id::PATH])?;
                self.links.push(
                    // Translators: a line about an attachment of an e-mail message;
                    // {name} is its name and {link} a path or web address.
                    gettext("“{name}” is not in this message, which has only a link to it: {link}")
                        .fill(&[("name", &name), ("link", &link)]),
                );
                continue;
            }
            self.items.push(Item {
                name,
                size: data.map_or(0, |data| data.len),
                content: data.map_or_else(
                    || Content::Bytes(Arc::from([])),
                    |data| Content::File(Cursor::of(data)),
                ),
            });
        }
        Ok(())
    }

    /// The header and the text to show in place of the file: the plain text, else the
    /// web page.
    pub(in crate::archive) fn shown(&self) -> impl Iterator<Item = &Content> {
        let named = |name: &str| {
            self.items
                .iter()
                .take(4)
                .find(|item| item.name == name && !matches!(item.content, Content::File(_)))
                .map(|item| &item.content)
        };
        let text = named(names::TEXT).or_else(|| named(names::HTML));
        named(names::HEADERS).into_iter().chain(text)
    }
}

/// Sender (`Name <address>`, or one of the two), subject and date of the message
/// `file`, from its properties; `None` when it is another compound file. The kept
/// header of the message is read only for what the properties do not say.
pub(super) fn summary(file: &mut File) -> io::Result<Option<(String, String, Option<SystemTime>)>> {
    if !file.layout.has_stream(ROOT, PROPERTIES) {
        return Ok(None);
    }
    let mut message = Properties::read(file, ROOT, 32, Charset::Guess)?;
    let page = |id| message.integer(id).and_then(Charset::of_code_page);
    if let Some(charset) = page(id::CODE_PAGE).or_else(|| page(id::BODY_CODE_PAGE)) {
        message.charset = charset;
    }
    let mut sender = message.string(file, id::SENT_FOR_NAME)?;
    if sender.is_empty() {
        sender = message.string(file, id::SENDER_NAME)?;
    }
    if sender.is_empty() {
        let addresses = [
            id::SENT_FOR_MAIL_ADDRESS,
            id::SENT_FOR_ADDRESS,
            id::SENDER_MAIL_ADDRESS,
            id::SENDER_ADDRESS,
        ];
        sender = message.first_string(file, &addresses)?;
    }
    let mut subject = message.subject(file)?;
    let mut date = message
        .time(id::SUBMITTED)
        .or_else(|| message.time(id::DELIVERED));
    if sender.is_empty() || subject.is_empty() || date.is_none() {
        let stored = message.long_string(file, id::HEADERS, MAX_STRING)?;
        let kept = stored.as_bytes();
        if sender.is_empty() {
            sender = header::value(kept, "from")
                .map(|from| mailbox(&from))
                .unwrap_or_default();
        }
        if subject.is_empty() {
            subject = header::value(kept, "subject")
                .map(|value| header::readable(&value))
                .unwrap_or_default();
        }
        date = date.or_else(|| header::value(kept, "date").and_then(|date| header::date(&date)));
    }
    Ok(Some((
        sender,
        subject,
        date.or_else(|| message.time(id::CREATED)),
    )))
}

/// Reads `content` of the message `file`.
pub(in crate::archive) fn open<'a, C>(
    file: C,
    content: &Content,
) -> io::Result<Box<dyn Read + Send + 'a>>
where
    C: std::borrow::BorrowMut<File> + Send + 'a,
{
    let nothing = || Box::new(io::empty());
    Ok(match content {
        Content::Bytes(bytes) => Box::new(io::Cursor::new(bytes.clone())),
        Content::Text {
            cursor,
            kind,
            charset,
        } => Box::new(PartReader::text(
            StreamReader::new(file, cursor.clone()),
            *kind,
            *charset,
        )),
        Content::File(cursor) => Box::new(StreamReader::new(file, cursor.clone())),
        Content::Rtf(cursor) => match Decompressor::new(StreamReader::new(file, cursor.clone()))? {
            Some(rtf) => Box::new(rtf),
            None => nothing(),
        },
        Content::InRtf(cursor, kind) => {
            match Decompressor::new(StreamReader::new(file, cursor.clone()))? {
                Some(rtf) => Box::new(PartReader::text(
                    RtfReader::new(rtf, *kind == PartKind::Html),
                    *kind,
                    // The reader gives UTF-8.
                    Some(Charset::Guess),
                )),
                None => nothing(),
            }
        }
        Content::Storage(..) => return Err(io::ErrorKind::InvalidInput.into()),
    })
}

/// [`open`] for a file of its own, also for a storage of it.
pub(in crate::archive) fn open_whole(
    file: File,
    content: &Content,
) -> io::Result<Box<dyn Read + Send>> {
    if let Content::Storage(storage, message) = *content {
        let plan = Plan::new(&file.layout, storage, message).ok_or(io::ErrorKind::InvalidData)?;
        return Ok(Box::new(plan.open(file)));
    }
    open(file, content)
}

/// The header and the text of the message in the file `reader` for a viewer; `None`
/// when it is no message saved by Outlook.
pub(in crate::archive) fn text(
    reader: Box<dyn crate::vfs::ReadSeek + Send>,
    cancel: &crate::vfs::CancelToken,
) -> io::Result<Option<impl Read + use<>>> {
    let mut file = Compound::open(reader, cancel)?;
    let Some(message) = Message::read(&mut file)? else {
        return Ok(None);
    };
    let mut shown = message.shown();
    let header = match shown.next() {
        Some(Content::Bytes(header)) => header.clone(),
        _ => Arc::from([]),
    };
    let mut text = match shown.next() {
        Some(text) => open(file, text)?,
        None => Box::new(io::empty()),
    };
    // A web page may start with a mark for browsers, which is none inside a text.
    let mut start = Vec::new();
    (&mut text).take(3).read_to_end(&mut start)?;
    if start == "\u{feff}".as_bytes() {
        start.clear();
    }
    Ok(Some(
        io::Cursor::new(header)
            .chain(&b"\n"[..])
            .chain(io::Cursor::new(start))
            .chain(text),
    ))
}
