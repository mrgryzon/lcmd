//! Mailboxes in one file (mbox): which files are one, and the messages in it.
//!
//! Each message comes after a line `From ann@example.org Tue Nov 14 22:13:20 2023`. Such
//! a line separates messages only with a date in it and a header field after it, so a
//! text with "From " at the start of a line stays one message. Programs that store
//! messages put a `>` before such lines of a text (`>From `), some also before `>From `,
//! and nothing in the file says which: the `>` is never taken away, and a message is
//! given byte for byte as it is stored.
//!
//! Some programs do not mark such lines and store the length of the message instead
//! (`Content-Length`). A sender can write that field, too, and other programs leave a
//! wrong one behind: it counts only if a separator, or the end of the file, is exactly
//! where it says.
//!
//! [`Messages`] reads the file once from start to end in a window of [`WINDOW`] bytes and
//! never goes back. It keeps the place and the name of a message until it knows where the
//! message ends: of one with a length these can be up to [`MAX_PENDING`].

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use memchr::memmem::Finder;

use super::header::{self, field_name};
use super::names::{self, MessageName, ends_with};
use super::summary;
use crate::archive::{HEAD_BYTES, is_named_like_other_formats};
use crate::time::days_from_civil;
use crate::vfs::CancelToken;

/// The most messages listed: what is kept of each is its name and a member of the index,
/// below 1 KiB. With a few more the hash table of the index would double, to twice the
/// memory for all of them.
pub(in crate::archive) const MAX_MESSAGES: usize = 450_000;
/// The most separators inside a message with a length that wait for its end. With more
/// of them the length counts as wrong.
const MAX_PENDING: usize = 10_000;
/// Bytes of the file in memory.
const WINDOW: usize = 1024 * 1024;
/// The longest separator.
const MAX_SEPARATOR: usize = 1000;
/// Bytes after the start of a separator that tell whether it is one: it and the name of
/// a header field.
const LOOK: usize = 2 * MAX_SEPARATOR;
/// The most looked at of the header of a message. What comes later is not seen.
const HEADER_LIMIT: usize = 64 * 1024;
/// Bytes kept before a separator, to see an empty line there.
const BEHIND: usize = 4;
const FROM: &[u8] = b"From ";

/// What mail programs call their mailboxes.
const SUFFIXES: [&str; 2] = [".mbox", ".mbx"];

/// What the name and the folder of a file tell about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::archive) enum MailboxName {
    /// `.mbox` or `.mbx`: a mailbox, if the content is one. Other programs give their
    /// files these names, too.
    Marked,
    /// A name without an ending (`Sent`), as for most mailboxes and for many other files,
    /// or any name in a folder of mailboxes (`/var/mail/ann.smith`).
    Unmarked,
}

impl MailboxName {
    /// For the file `name` in the folder called `folder`, if that is known.
    pub(in crate::archive) fn of(name: &str, folder: Option<&str>) -> Option<Self> {
        if is_marked(name) {
            return Some(Self::Marked);
        }
        if name.is_empty() || MessageName::of(name).is_some() || is_named_like_other_formats(name) {
            return None;
        }
        // Of the mail server, and of Thunderbird.
        let of_mailboxes = |folder: &str| {
            folder.eq_ignore_ascii_case("mail")
                || folder == "Local Folders"
                || ends_with(folder, ".sbd")
        };
        // A dot at the start is no ending.
        (!name.strip_prefix('.').unwrap_or(name).contains('.') || folder.is_some_and(of_mailboxes))
            .then_some(Self::Unmarked)
    }
}

/// Whether `name` ends as only mailboxes do.
pub(in crate::archive) fn is_marked(name: &str) -> bool {
    SUFFIXES.iter().any(|suffix| ends_with(name, suffix))
}

/// Whether a file that starts with `head` is a mailbox.
pub(in crate::archive) fn is_mailbox(head: &[u8]) -> bool {
    separator(head).is_some()
}

/// [`is_mailbox`] for the file `reader`. Leaves it anywhere.
pub(in crate::archive) fn holds_messages<R: Read + Seek + ?Sized>(
    reader: &mut R,
) -> io::Result<bool> {
    reader.rewind()?;
    let mut head = Vec::with_capacity(HEAD_BYTES);
    reader.take(HEAD_BYTES as u64).read_to_end(&mut head)?;
    Ok(is_mailbox(&head))
}

/// Whether the local file `path` is a mailbox by its name, its folder and its content.
/// Only a regular file that may be one is read.
pub(in crate::archive) fn probe_file(path: &Path) -> bool {
    let folder = path.parent().and_then(Path::file_name);
    let folder = folder.map(|folder| folder.to_string_lossy());
    path.file_name()
        .is_some_and(|name| MailboxName::of(&name.to_string_lossy(), folder.as_deref()).is_some())
        && std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
        && File::open(path)
            .and_then(|mut file| holds_messages(&mut file))
            .unwrap_or(false)
}

/// The line between two messages.
#[derive(Debug, PartialEq, Eq)]
struct Separator {
    /// With its line end.
    len: usize,
    /// When the message was stored, if the line says it.
    time: Option<SystemTime>,
}

/// The separator that `text` starts with, if it does. `text` has [`LOOK`] bytes, unless
/// the file ends before.
fn separator(text: &[u8]) -> Option<Separator> {
    let line = text.strip_prefix(FROM)?;
    let line = &line[..line.len().min(MAX_SEPARATOR)];
    let line = &line[..memchr::memchr(b'\n', line)?];
    let len = FROM.len() + line.len() + 1;
    let next = &text[len..text.len().min(LOOK)];
    let next = &next[..memchr::memchr(b'\n', next).unwrap_or(next.len())];
    let time = match line.trim_ascii() {
        // Thunderbird leaves the date out at times, but always starts the header itself.
        b"" | b"-" => {
            let field = field_name(next)?;
            if !field.eq_ignore_ascii_case(b"X-Mozilla-Status") {
                return None;
            }
            None
        }
        line => {
            // Several of them come from the times of UUCP.
            if field_name(next).is_none() && !next.starts_with(b">From ") {
                return None;
            }
            let seconds = separator_date(&String::from_utf8_lossy(line))?;
            u64::try_from(seconds)
                .ok()
                .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
        }
    };
    Some(Separator { len, time })
}

/// The date in a separator, in seconds since 1970: after the sender, which may have
/// spaces, `Tue Nov 14 22:13:20 2023`, also without the seconds and with a zone before or
/// after the year, or as in a header, `Tue, 14 Nov 2023 22:13:20 +0100`.
fn separator_date(line: &str) -> Option<i64> {
    let words: Vec<&str> = line.split_ascii_whitespace().collect();
    (0..words.len()).find_map(|at| {
        let day = words[at].trim_end_matches(',');
        let is_day = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
            .iter()
            .any(|name| day.eq_ignore_ascii_case(name));
        if !is_day {
            return None;
        }
        let rest = &words[at + 1..words.len().min(at + 7)];
        clock_date(rest).or_else(|| {
            let time = header::date(&rest.join(" "))?;
            i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
        })
    })
}

/// `Nov 14 22:13:20 2023`.
fn clock_date(words: &[&str]) -> Option<i64> {
    let number = |text: &str, digits: std::ops::RangeInclusive<usize>| -> Option<i64> {
        (digits.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let [month, day, clock, rest @ ..] = words else {
        return None;
    };
    let month = header::month(month).filter(|_| month.len() == 3)?;
    let day = number(day, 1..=2).filter(|day| (1..=31).contains(day))?;
    let mut clock = clock.split(':');
    let hour = number(clock.next()?, 1..=2).filter(|hour| *hour < 24)?;
    let minute = number(clock.next()?, 2..=2).filter(|minute| *minute < 60)?;
    let second = clock
        .next()
        .map_or(Some(0), |second| number(second, 2..=2))?;
    if second > 60 || clock.next().is_some() {
        return None;
    }
    let year = |word: Option<&&str>| number(word?, 4..=4);
    let (year, zone) = match year(rest.first()) {
        Some(year) => (year, rest.get(1)),
        None => (year(rest.get(1))?, rest.first()),
    };
    let zone = zone.map_or(0, |zone| header::zone_minutes(zone));
    let days = days_from_civil(year, month, u8::try_from(day).ok()?);
    Some(days * 86_400 + hour * 3600 + (minute - zone) * 60 + second)
}

/// A message of a mailbox.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::archive) struct Message {
    /// Where it starts, after its separator.
    pub start: u64,
    pub len: u64,
    /// A safe file name, not yet different from those of other messages.
    pub name: String,
    /// When it was sent, else when it was stored.
    pub time: Option<SystemTime>,
}

/// A separator and what follows it, whose end is not known.
struct Found {
    /// Where the separator is.
    at: u64,
    /// The length of the empty line before it, 0 without one.
    blank: u64,
    start: u64,
    /// Where the header ends, with the empty line after it.
    body: Option<u64>,
    /// Where the message ends if its length is right.
    claimed: Option<u64>,
    name: String,
    time: Option<SystemTime>,
    /// Made by a mail program to keep its own data in the mailbox.
    internal: bool,
}

/// What the header of a message says.
#[derive(Default)]
struct Header {
    name: String,
    date: Option<SystemTime>,
    length: Option<u64>,
    internal: bool,
}

impl Header {
    /// `named`: also what the name needs.
    fn read(raw: &[u8], stored: Option<SystemTime>, named: bool) -> Self {
        const FIELDS: [&str; 7] = [
            "content-length",
            "from",
            "subject",
            "date",
            "x-mozilla-status",
            "x-imap",
            "x-imapbase",
        ];
        let known = |name: &[u8]| {
            FIELDS
                .iter()
                .position(|field| name.eq_ignore_ascii_case(field.as_bytes()))
        };
        let mut values: [Option<String>; FIELDS.len()] = Default::default();
        let wanted = |name: &[u8]| known(name).is_some_and(|field| named || field == 0);
        for (name, value) in header::fields_if(raw, wanted) {
            if let Some(field) = known(name.as_bytes()) {
                values[field].get_or_insert(value);
            }
        }
        let [length, from, subject, date, status, imap, imap_base] = values;
        let length = length
            .filter(|length| length.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|length| length.parse().ok());
        if !named {
            return Self {
                length,
                ..Self::default()
            };
        }
        let sender = from.and_then(|from| summary::clean(&summary::mailbox(&from)));
        let subject = subject.and_then(|subject| summary::clean(&header::readable(&subject)));
        let date = date.and_then(|date| header::date(&date)).or(stored);
        // Dovecot and Pine keep the numbers and marks of the messages in one of their own.
        let internal = (imap.is_some() || imap_base.is_some())
            && sender.as_deref() == Some("Mail System Internal Data")
            && subject.as_deref() == Some("DON'T DELETE THIS MESSAGE -- FOLDER INTERNAL DATA");
        // Thunderbird: deleted, and still there until the folder is compacted.
        let deleted = status
            .and_then(|status| u32::from_str_radix(&status, 16).ok())
            .is_some_and(|status| status & 0x8 != 0);
        Self {
            name: names::in_mailbox(date, sender.as_deref(), subject.as_deref(), deleted),
            date,
            length,
            internal,
        }
    }
}

/// The part of the file in memory.
struct Window<R> {
    reader: R,
    cancel: CancelToken,
    bytes: Vec<u8>,
    /// Where it is in the file.
    offset: u64,
    /// The file ends with it.
    last: bool,
}

impl<R: Read> Window<R> {
    /// Drops the bytes before `from` and fills the window up.
    fn advance(&mut self, from: usize) -> io::Result<()> {
        self.bytes.drain(..from);
        self.offset += from as u64;
        while self.bytes.len() < WINDOW && !self.last {
            if self.cancel.is_cancelled() {
                return Err(io::Error::other("cancelled"));
            }
            let room = (WINDOW - self.bytes.len()) as u64;
            // Less than asked for only at the end.
            let count = (&mut self.reader).take(room).read_to_end(&mut self.bytes)?;
            self.last = (count as u64) < room;
        }
        Ok(())
    }

    /// Has `count` bytes from `at` on in memory, or all to the end of the file, and
    /// [`BEHIND`] before. Where `at` is then.
    fn ensure(&mut self, at: usize, count: usize) -> io::Result<usize> {
        if self.last || self.bytes.len() - at >= count {
            return Ok(at);
        }
        let from = at.saturating_sub(BEHIND);
        self.advance(from)?;
        Ok(at - from)
    }

    /// The length of the empty line that ends at `at`, 0 without one.
    fn blank_before(&self, at: usize) -> u64 {
        let before = &self.bytes[..at];
        if before.ends_with(b"\n\r\n") {
            2
        } else {
            u64::from(before.ends_with(b"\n\n"))
        }
    }
}

/// The messages of a mailbox, in the order of the file.
pub(in crate::archive) struct Messages<R> {
    window: Window<R>,
    /// Where the next separator is looked for, in the window.
    at: usize,
    begun: bool,
    /// The size of the file: a longer message is none.
    size: u64,
    /// The separator of the message whose end is not known, and those after it.
    current: Option<Found>,
    waiting: VecDeque<Found>,
    /// Where the file ends, and the empty line before that.
    end: Option<(u64, u64)>,
    given: bool,
    /// Whether [`Message::name`] and [`Message::time`] are given.
    pub named: bool,
}

impl<R: Read> Messages<R> {
    /// `size`: how large the file `reader` is.
    pub(in crate::archive) fn new(reader: R, size: u64, cancel: CancelToken) -> Self {
        Self {
            window: Window {
                reader,
                cancel,
                bytes: Vec::new(),
                offset: 0,
                last: false,
            },
            at: 0,
            begun: false,
            size,
            current: None,
            waiting: VecDeque::new(),
            end: None,
            given: false,
            named: true,
        }
    }

    pub(in crate::archive) fn next(&mut self) -> io::Result<Option<Message>> {
        loop {
            while let Some((found, end)) = self.ended() {
                let first = !std::mem::replace(&mut self.given, true);
                if first && found.internal {
                    continue;
                }
                return Ok(Some(Message {
                    start: found.start,
                    len: end - found.start,
                    name: found.name,
                    time: found.time,
                }));
            }
            if self.end.is_some() {
                return Ok(None);
            }
            if let Some(found) = self.find()? {
                self.waiting.push_back(found);
            } else {
                let len = self.window.bytes.len();
                let end = self.window.offset + len as u64;
                self.end = Some((end, self.window.blank_before(len)));
            }
        }
    }

    /// The first message whose end is known, and that.
    fn ended(&mut self) -> Option<(Found, u64)> {
        if self.current.is_none() {
            self.current = self.waiting.pop_front();
        }
        let current = self.current.as_mut()?;
        if let Some(claimed) = current.claimed {
            let inside = self.waiting.partition_point(|found| found.at < claimed);
            let next = self
                .waiting
                .get(inside)
                .map(|found| (found.at, found.blank));
            let right = match next.or(self.end) {
                Some((at, blank)) => at == claimed || blank > 0 && at == claimed + blank,
                None if self.waiting.len() < MAX_PENDING => return None,
                None => false,
            };
            if right {
                self.waiting.drain(..inside);
                return self.current.take().map(|found| (found, claimed));
            }
            current.claimed = None;
        }
        let next = self.waiting.front().map(|found| (found.at, found.blank));
        let (at, blank) = next.or(self.end)?;
        // The empty line belongs to the separator, unless it ends the header.
        let end = (at - blank).max(current.body.unwrap_or(current.start));
        self.current.take().map(|found| (found, end))
    }

    /// The next separator and the header after it.
    fn find(&mut self) -> io::Result<Option<Found>> {
        let finder = Finder::new(b"\nFrom ");
        loop {
            let at = if self.begun {
                match finder.find(&self.window.bytes[self.at..]) {
                    Some(found) => self.at + found + 1,
                    None if self.window.last => return Ok(None),
                    None => {
                        // The start of one may be at the end of the window.
                        let rest = self.window.bytes.len().saturating_sub(FROM.len());
                        self.at = self.at.max(rest);
                        let from = self.at.saturating_sub(BEHIND);
                        self.window.advance(from)?;
                        self.at -= from;
                        continue;
                    }
                }
            } else {
                self.begun = true;
                0
            };
            let at = self.window.ensure(at, LOOK)?;
            // Not the line end before it again.
            self.at = at;
            if let Some(separator) = separator(&self.window.bytes[at..]) {
                return self.header(at, &separator).map(Some);
            }
        }
    }

    /// Reads the header after `separator` at `at` in the window.
    fn header(&mut self, at: usize, separator: &Separator) -> io::Result<Found> {
        let blank = self.window.blank_before(at);
        let place = self.window.offset + at as u64;
        let start = self
            .window
            .ensure(at + separator.len, HEADER_LIMIT + LOOK)?;
        let bytes = &self.window.bytes;
        let limit = bytes.len().min(start + HEADER_LIMIT);
        let mut end = start;
        let mut body = None;
        while let Some(len) = memchr::memchr(b'\n', &bytes[end..limit]) {
            let line = &bytes[end..end + len];
            if matches!(line, b"" | b"\r") {
                body = Some(self.window.offset + (end + len + 1) as u64);
                break;
            }
            // Or many separators would each look through those after them.
            if line.starts_with(FROM) && self::separator(&bytes[end..]).is_some() {
                break;
            }
            end += len + 1;
        }
        let header = Header::read(&bytes[start..end], separator.time, self.named);
        // The line end before the next separator is looked for, too.
        self.at = end - 1;
        let claimed = body
            .zip(header.length)
            .and_then(|(body, length)| body.checked_add(length))
            .filter(|&end| end <= self.size);
        Ok(Found {
            at: place,
            blank,
            start: self.window.offset + start as u64,
            body,
            claimed,
            name: header.name,
            time: header.date,
            internal: header.internal,
        })
    }
}
