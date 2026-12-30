//! Which files are messages, and safe names for what is inside.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::compound;
use super::header::field_name;
use super::stored::Storage;
use crate::archive::{HEAD_BYTES, VIEW_DECODER_MEMORY, is_named_like_other_formats};
use crate::time::civil_from_days;
use crate::vfs::CancelToken;

/// The members every message has the same names for.
pub(in crate::archive) const HEADERS: &str = "headers.txt";
pub(in crate::archive) const TEXT: &str = "message.txt";
pub(in crate::archive) const HTML: &str = "message.html";
pub(in crate::archive) const RTF: &str = "message.rtf";
pub(in crate::archive) const OMITTED: &str = "omitted.txt";

const SUFFIX: &str = ".eml";
/// Messages and templates of Outlook.
pub(in crate::archive) const OUTLOOK_SUFFIX: &str = ".msg";
const TEMPLATE_SUFFIX: &str = ".oft";
/// A name stays well below the 255 bytes file systems allow, so that a number still
/// fits.
const MAX_NAME: usize = 200;
/// How much of a compressed file is read to see whether it holds a message: more than
/// a block of any codec, before whose end nothing can be decompressed (bzip2: 900 kB).
const PACKED_HEAD: u64 = 1024 * 1024;
/// A longer ending is a part of the name.
const MAX_EXTENSION: usize = 20;

/// What the name of a file tells about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::archive) enum MessageName {
    /// `.eml`, or a name only a message in a Maildir has: with its size (`,S=1234`) or its
    /// flags (`:2,S`).
    Message,
    /// A name like those in a Maildir (`1700000000.M1P2.host`), which other files may
    /// have, too: a message in a folder `cur` or `new`. Never the name of an archive or
    /// image (`1700000000.backup.tar.gz`).
    InMaildir,
    /// `.msg` or `.oft`: a message saved by Outlook, if the content is one. Other
    /// programs give their files these names, too.
    Outlook,
}

impl MessageName {
    pub(in crate::archive) fn of(name: &str) -> Option<Self> {
        if ends_with(name, SUFFIX) {
            return Some(Self::Message);
        }
        if ends_with(name, OUTLOOK_SUFFIX) || ends_with(name, TEMPLATE_SUFFIX) {
            return Some(Self::Outlook);
        }
        // Seconds since 1970, something unique, the name of the host.
        let (seconds, rest) = name.split_once('.')?;
        if !(9..=11).contains(&seconds.len()) || !seconds.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // The flags are letters. Where a name cannot have a colon, programs take another
        // character, and a name from an archive is shown on Windows with a wide one.
        let flagged = rest
            .rsplit_once("2,")
            .filter(|(_, flags)| flags.bytes().all(|b| b.is_ascii_alphabetic()))
            .and_then(|(before, _)| before.strip_suffix([':', ';', '!', '\u{FF1A}']));
        let (rest, flags) = match flagged {
            Some(before) => (before, true),
            None => (rest, false),
        };
        let mut fields = rest.split(',');
        let (unique, host) = fields.next()?.split_once('.')?;
        if unique.is_empty() || host.is_empty() {
            return None;
        }
        let size = fields.any(|field| {
            field
                .strip_prefix("S=")
                .or_else(|| field.strip_prefix("s="))
                .is_some_and(|size| !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit()))
        });
        if flags || size {
            Some(Self::Message)
        } else if is_named_like_other_formats(name) {
            None
        } else {
            Some(Self::InMaildir)
        }
    }

    /// Whether a file of this name in the folder called `folder` may be a message.
    pub(in crate::archive) fn fits(self, folder: Option<&str>) -> bool {
        self != Self::InMaildir || matches!(folder, Some("cur" | "new"))
    }
}

/// Whether `name` has this ending after something else, in upper or lower case.
pub(in crate::archive) fn ends_with(name: &str, suffix: &str) -> bool {
    name.len() > suffix.len()
        && name
            .get(name.len() - suffix.len()..)
            .is_some_and(|ending| ending.eq_ignore_ascii_case(suffix))
}

/// Whether the file `reader` with a name of the kind `named` is a message by its
/// content, also a compressed or encrypted one. Where the name alone does not tell, a
/// compressed file must hold a message. Leaves `reader` anywhere.
pub(in crate::archive) fn holds_message<R: Read + Seek + ?Sized>(
    named: MessageName,
    reader: &mut R,
    cancel: &CancelToken,
) -> io::Result<bool> {
    if named == MessageName::Outlook {
        return compound::holds_message(reader, cancel);
    }
    reader.rewind()?;
    let mut head = Vec::with_capacity(HEAD_BYTES);
    (&mut *reader)
        .take(HEAD_BYTES as u64)
        .read_to_end(&mut head)?;
    let Storage::Compressed(codec) = Storage::of(&head) else {
        return Ok(is_message(&head));
    };
    if named == MessageName::Message {
        return Ok(true);
    }
    reader.rewind()?;
    let mut packed = Vec::new();
    reader.take(PACKED_HEAD).read_to_end(&mut packed)?;
    let mut text = Vec::with_capacity(HEAD_BYTES);
    if let Ok(decoder) = codec.decoder_within(Box::new(Cursor::new(packed)), VIEW_DECODER_MEMORY) {
        // What comes before an error counts: `packed` may end inside the file.
        let _ = decoder.take(HEAD_BYTES as u64).read_to_end(&mut text);
    }
    Ok(Storage::of(&text) == Storage::Plain && is_message(&text))
}

/// Whether a file that starts with `head` is a message, also a compressed or
/// encrypted one. Only for names [`MessageName`] knows: other texts start like that,
/// too.
pub(in crate::archive) fn is_message(head: &[u8]) -> bool {
    if Storage::of(head) != Storage::Plain {
        return true;
    }
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let mut lines = head
        .split(|&byte| byte == b'\n')
        .map(<[u8]>::trim_ascii_end)
        .skip_while(|line| line.is_empty())
        .peekable();
    lines.next_if(|line| line.starts_with(b"From "));
    let known = |name: &[u8]| {
        const FIELDS: [&str; 22] = [
            "arc-seal",
            "authentication-results",
            "bcc",
            "cc",
            "content-type",
            "date",
            "delivered-to",
            "dkim-signature",
            "envelope-to",
            "from",
            "message-id",
            "mime-version",
            "received",
            "reply-to",
            "resent-from",
            "return-path",
            "sender",
            "status",
            "subject",
            "to",
            "x-original-to",
            "x-envelope-to",
        ];
        FIELDS
            .iter()
            .any(|field| name.eq_ignore_ascii_case(field.as_bytes()))
    };
    let mut first = true;
    for line in lines {
        if line.is_empty() {
            return false;
        }
        match field_name(line) {
            Some(name) if known(name) => return true,
            None if first => return false,
            // Folded lines, and what programs put between the fields by mistake.
            Some(_) | None => {}
        }
        first = false;
    }
    false
}

/// Whether the local file `path` is a message by its name and content, wherever it
/// is. A file that cannot be read counts by its name, so that opening it says why.
pub(in crate::archive) fn probe_file(path: &Path) -> bool {
    let Some(named) = path
        .file_name()
        .and_then(|name| MessageName::of(&name.to_string_lossy()))
    else {
        return false;
    };
    File::open(path)
        .and_then(|mut file| holds_message(named, &mut file, &CancelToken::default()))
        .unwrap_or(true)
}

/// `text` without what a file name cannot have on any system, or what disguises it.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => out.push('_'),
            // Characters that change the direction of text, and byte order marks.
            '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}' => {}
            _ if ch.is_whitespace() || ch.is_control() => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            _ => out.push(ch),
        }
    }
    out.truncate(out.trim_end_matches([' ', '.']).len());
    out
}

/// `text` cut to `limit` bytes, not inside a character.
fn cut(text: &str, limit: usize) -> &str {
    text[..text.floor_char_boundary(limit)].trim_end()
}

/// The name and the ending of `name`, with its dot.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= MAX_EXTENSION => name.split_at(dot),
        _ => (name, ""),
    }
}

/// The name an attachment of `media_type` has, made safe: one name, never a path.
pub(in crate::archive) fn file(given: &str, media_type: &str) -> String {
    // Old programs give the whole path.
    let is_path = given.starts_with(['/', '\\', '~'])
        || given.starts_with("../")
        || given.starts_with("..\\")
        || given.get(1..3) == Some(":\\");
    let given = if is_path {
        given.rsplit(['/', '\\']).next().unwrap_or(given)
    } else {
        given
    };
    let name = clean(given);
    if name.is_empty() {
        return unnamed(media_type);
    }
    let (stem, extension) = split_extension(&name);
    format!("{}{extension}", cut(stem, MAX_NAME - extension.len()))
}

/// `name` as the name of an attached message, which opens again.
pub(in crate::archive) fn with_eml(name: String) -> String {
    with_suffix(name, SUFFIX)
}

/// `name` with the ending `suffix`, which it may have already.
pub(in crate::archive) fn with_suffix(name: String, suffix: &str) -> String {
    if name.to_ascii_lowercase().ends_with(suffix) {
        name
    } else {
        format!("{name}{suffix}")
    }
}

/// The name of an attached message without one: its subject.
pub(in crate::archive) fn message(subject: Option<&str>) -> String {
    let subject = super::header::readable(subject.unwrap_or_default());
    message_called(&subject, SUFFIX)
}

/// The name with the ending `suffix` of an attached message that is called `subject`.
pub(in crate::archive) fn message_called(subject: &str, suffix: &str) -> String {
    let subject = clean(subject);
    let subject = cut(&subject, MAX_NAME - suffix.len());
    let name = if subject.is_empty() {
        "attached message"
    } else {
        subject
    };
    format!("{name}{suffix}")
}

/// The most bytes of a sender in the name of a message of a mailbox.
const MAX_SENDER: usize = 60;

/// The name of a message of a mailbox: when it was sent, by whom and its subject.
/// `time` is in UTC, whatever the time zone here is, so that names in their order are in
/// order of time and always the same. `deleted`: marked so by the mail program.
pub(in crate::archive) fn in_mailbox(
    time: Option<SystemTime>,
    sender: Option<&str>,
    subject: Option<&str>,
    deleted: bool,
) -> String {
    let seconds = time
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_secs()).ok());
    let mut name = match seconds {
        Some(seconds) => {
            let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
            let second = seconds.rem_euclid(86_400);
            format!(
                "{year:04}-{month:02}-{day:02} {:02}.{:02}.{:02}",
                second / 3600,
                second / 60 % 60,
                second % 60
            )
        }
        None => "0000-00-00 00.00.00".to_owned(),
    };
    let or = |text: Option<&str>, none: &str| {
        let text = clean(text.unwrap_or_default());
        if text.is_empty() {
            none.to_owned()
        } else {
            text
        }
    };
    name.push(' ');
    name.push_str(cut(&or(sender, "(no sender)"), MAX_SENDER));
    name.push_str(" - ");
    name.push_str(&or(subject, "(no subject)"));
    let ending = if deleted { " (deleted).eml" } else { SUFFIX };
    format!("{}{ending}", cut(&name, MAX_NAME - ending.len()))
}

/// The name of an attachment that has none, by its type.
pub(in crate::archive) fn unnamed(media_type: &str) -> String {
    let (main, sub) = media_type.split_once('/').unwrap_or((media_type, ""));
    let extension = match sub {
        "plain" => "txt",
        "html" => "html",
        "css" => "css",
        "csv" => "csv",
        "calendar" | "ics" => "ics",
        "vcard" | "x-vcard" | "directory" => "vcf",
        "rtf" | "richtext" => "rtf",
        "xml" => "xml",
        "json" => "json",
        "jpeg" | "jpg" | "pjpeg" => "jpg",
        "png" | "x-png" => "png",
        "gif" => "gif",
        "bmp" | "x-ms-bmp" => "bmp",
        "tiff" => "tif",
        "webp" => "webp",
        "svg+xml" => "svg",
        "heic" => "heic",
        "mpeg" if main == "audio" => "mp3",
        "mpeg" => "mpg",
        "wav" | "x-wav" => "wav",
        "ogg" => "ogg",
        "mp4" if main == "audio" => "m4a",
        "mp4" => "mp4",
        "quicktime" => "mov",
        "pdf" => "pdf",
        "zip" | "x-zip-compressed" => "zip",
        "gzip" | "x-gzip" => "gz",
        "msword" => "doc",
        "vnd.ms-excel" => "xls",
        "vnd.ms-powerpoint" => "ppt",
        "vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "vnd.oasis.opendocument.text" => "odt",
        "vnd.oasis.opendocument.spreadsheet" => "ods",
        "ms-tnef" | "vnd.ms-tnef" => "dat",
        "pkcs7-signature" | "x-pkcs7-signature" => "p7s",
        "pkcs7-mime" | "x-pkcs7-mime" => "p7m",
        "pgp-signature" | "pgp-keys" | "pgp-encrypted" => "asc",
        _ if matches!(main, "text" | "message") => "txt",
        _ => "bin",
    };
    let name = match main {
        "image" => "picture",
        // Reports of mail servers.
        "message" => "report",
        _ => "part",
    };
    format!("{name}.{extension}")
}

/// Gives the members of one message different names, also where upper and lower case
/// are the same.
#[derive(Default)]
pub(in crate::archive) struct UniqueNames {
    /// Each name in lower case, with the number tried last for it.
    taken: HashMap<String, usize>,
}

impl UniqueNames {
    /// `name`, or `name (2).ext` and so on when it is taken.
    pub(in crate::archive) fn add(&mut self, name: &str) -> String {
        let key = name.to_lowercase();
        let Some(mut number) = self.taken.get(&key).copied() else {
            self.taken.insert(key, 1);
            return name.to_owned();
        };
        let (stem, extension) = split_extension(name);
        loop {
            number += 1;
            let numbered = format!("{stem} ({number}){extension}");
            if !self.taken.contains_key(&numbered.to_lowercase()) {
                self.taken.insert(numbered.to_lowercase(), 1);
                self.taken.insert(key, number);
                return numbered;
            }
        }
    }
}
