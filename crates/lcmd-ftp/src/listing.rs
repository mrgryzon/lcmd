//! What a server says about its files: the facts of `MLSD` and `MLST`
//! (RFC 3659) and the lines of `LIST`, which no standard describes.
//!
//! **No file is lost silently.** A listing that leaves out a file makes a copy
//! incomplete without anyone noticing, and a move would then delete the folder
//! it came from. So only lines that cannot be a file are skipped (empty
//! ones, `total 12`, the folder itself and its parent). Any other line that is
//! not understood fails the whole listing, with the line in the message; so
//! does a name that no file can have (with `/` or NUL), as a listing of a
//! plugin does.
//!
//! **Times.** `MLSD` gives UTC to the second. `LIST` gives the server's local
//! time, whose zone it does not say, to the minute for the last months and to
//! the day before that; it is taken as UTC, and the file system says that its
//! times are only good to a day ([`Listed::exact`] is false).

use crate::time::{self, DAY};
use crate::uri::valid_name;

/// The most entries of a folder.
pub(crate) const MAX_ENTRIES: usize = 1_000_000;
/// The most bytes of a listing.
const MAX_BYTES: usize = 512 * 1024 * 1024;
/// The longest line of a listing: a name, its link target and the rest.
const MAX_LINE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    /// A link; the target when the server tells it.
    Link(Vec<u8>),
    Special,
}

/// One entry, its name as the server's bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listed {
    pub(crate) name: Vec<u8>,
    pub(crate) kind: Kind,
    pub(crate) size: Option<u64>,
    /// Seconds since 1970.
    pub(crate) modified: Option<i64>,
    /// `modified` is UTC to the second.
    pub(crate) exact: bool,
    pub(crate) mode: Option<u32>,
    pub(crate) uid: Option<u32>,
    pub(crate) gid: Option<u32>,
}

impl Listed {
    pub(crate) fn new(name: &[u8], kind: Kind) -> Self {
        Self {
            name: name.to_vec(),
            kind,
            size: None,
            modified: None,
            exact: false,
            mode: None,
            uid: None,
            gid: None,
        }
    }
}

/// What one line is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    Entry(Listed),
    /// `.` or `..`.
    Itself,
    /// Certainly not a file.
    Nothing,
}

/// Why a listing cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BadListing {
    /// A line that is not understood (cleaned, for the message).
    Line(String),
    /// A name no file can have.
    Name(String),
    TooBig,
}

fn number<T: std::str::FromStr>(text: &[u8]) -> Option<T> {
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(text).ok()?.parse().ok()
}

/// A line of `MLSD`, or of the reply to `MLST` without its leading space:
/// `fact=value;fact=value; name`.
pub(crate) fn parse_facts(line: &[u8]) -> Option<Line> {
    if line.is_empty() {
        return Some(Line::Nothing);
    }
    let space = line.iter().position(|byte| *byte == b' ')?;
    let (facts, name) = (&line[..space], &line[space + 1..]);
    if name.is_empty() || !(facts.is_empty() || facts.ends_with(b";")) {
        return None;
    }
    let mut entry = Listed::new(name, Kind::File);
    entry.exact = true;
    let mut special = false;
    for fact in facts.split(|byte| *byte == b';').filter(|f| !f.is_empty()) {
        let equals = fact.iter().position(|byte| *byte == b'=')?;
        let (key, value) = (fact[..equals].to_ascii_lowercase(), &fact[equals + 1..]);
        match key.as_slice() {
            b"type" => {
                let lower = value.to_ascii_lowercase();
                match lower.as_slice() {
                    b"file" => {}
                    b"dir" => entry.kind = Kind::Dir,
                    b"cdir" | b"pdir" => return Some(Line::Itself),
                    // `OS.unix=slink:target` or `OS.unix=symlink`.
                    _ if lower.starts_with(b"os.unix=slink") => {
                        entry.kind = Kind::Link(
                            value
                                .get(b"os.unix=slink:".len()..)
                                .unwrap_or_default()
                                .to_vec(),
                        );
                    }
                    _ if lower.starts_with(b"os.unix=symlink") => {
                        entry.kind = Kind::Link(Vec::new());
                    }
                    _ => special = true,
                }
            }
            b"size" | b"sizd" => entry.size = number(value),
            b"modify" => entry.modified = time::parse_time_val(value),
            b"unix.mode" => {
                entry.mode = std::str::from_utf8(value)
                    .ok()
                    .and_then(|text| u32::from_str_radix(text, 8).ok())
                    .map(|mode| mode & 0o7777);
            }
            b"unix.uid" => entry.uid = number(value),
            b"unix.gid" => entry.gid = number(value),
            _ => {}
        }
    }
    if special {
        entry.kind = Kind::Special;
    }
    if entry.kind != Kind::File {
        entry.size = None;
    }
    Some(Line::Entry(entry))
}

/// The facts of one entry, from the reply to `MLST` (a folder may call itself
/// "current folder" there).
pub(crate) fn parse_stat(line: &[u8]) -> Option<Listed> {
    let line = line.strip_prefix(b" ").unwrap_or(line);
    let space = line.iter().position(|byte| *byte == b' ')?;
    let facts = String::from_utf8_lossy(&line[..space]).to_ascii_lowercase();
    let own = ["type=cdir;", "type=pdir;"]
        .into_iter()
        .find_map(|own| facts.find(own).map(|at| at + "type=".len()));
    let mut line = line.to_vec();
    if let Some(at) = own.filter(|_| facts.len() == space) {
        line.remove(at);
    }
    match parse_facts(&line)? {
        Line::Entry(entry) => Some(entry),
        Line::Itself | Line::Nothing => None,
    }
}

/// A word of a line and where it ends.
struct Word<'a> {
    text: &'a [u8],
    end: usize,
}

fn words(line: &[u8]) -> Vec<Word<'_>> {
    // A date is among the first words; names may have any number of them.
    const MOST: usize = 24;
    let mut words = Vec::new();
    let mut at = 0;
    while at < line.len() && words.len() < MOST {
        let start = at + line[at..].iter().take_while(|byte| **byte == b' ').count();
        let end = start
            + line[start..]
                .iter()
                .take_while(|byte| **byte != b' ')
                .count();
        if end > start {
            words.push(Word {
                text: &line[start..end],
                end,
            });
        }
        at = end.max(at + 1);
    }
    words
}

fn mode_of(permissions: &[u8]) -> Option<u32> {
    let mut mode = 0;
    for (index, &byte) in permissions.iter().enumerate() {
        let bit = 0o400 >> index;
        let extra = 0o4000 >> (index / 3);
        mode |= match (index % 3, byte) {
            (_, b'-') => 0,
            (0, b'r') | (1, b'w') | (2, b'x') => bit,
            (2, b's') if index < 8 => bit | extra,
            (2, b'S' | b'l' | b'L') if index < 8 => extra,
            (2, b't') if index == 8 => bit | extra,
            (2, b'T') if index == 8 => extra,
            _ => return None,
        };
    }
    Some(mode)
}

const MONTHS: [&[u8]; 12] = [
    b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov", b"dec",
];

fn month(word: &[u8]) -> Option<i64> {
    let lower = word.to_ascii_lowercase();
    let short = lower.strip_suffix(b".").unwrap_or(&lower);
    MONTHS
        .iter()
        .position(|name| *name == short)
        .and_then(|index| i64::try_from(index + 1).ok())
}

/// `HH:MM` or `HH:MM:SS`.
fn clock(word: &[u8]) -> Option<(i64, i64, i64)> {
    let mut parts = word.split(|byte| *byte == b':');
    let mut next = || {
        parts
            .next()
            .filter(|part| part.len() <= 2)
            .map(number::<i64>)
    };
    let (hour, minute) = (next()??, next()??);
    let second = match next() {
        None => 0,
        Some(second) => second?,
    };
    (next().is_none() && hour < 24 && minute < 60 && second < 61).then_some((hour, minute, second))
}

/// The time of a date without a year: the last one that is not in the future
/// (but for a day, for the server's zone and clock).
fn recent(month: i64, day: i64, at: (i64, i64, i64), now: i64) -> Option<i64> {
    let year = time::year_of(now + DAY);
    // 29 February: up to eight years back.
    (0..=8)
        .filter_map(|back| time::seconds((year - back, month, day), at))
        .find(|seconds| *seconds <= now + DAY)
}

/// The date in `words[from..]`: how many words it takes, and the time (`None`
/// for a month in another language).
fn date(words: &[Word<'_>], from: usize, now: i64) -> Option<(usize, Option<i64>)> {
    let word = |index: usize| words.get(from + index).map(|word| word.text);
    let first = word(0)?;
    // 2026-12-24 14:36[:57[.123]] [+0100]
    if first.len() == 10 && first[4] == b'-' && first[7] == b'-' {
        let day = (
            number(&first[..4])?,
            number(&first[5..7])?,
            number(&first[8..])?,
        );
        let text = word(1)?;
        let whole = text.split(|byte| *byte == b'.').next()?;
        let at = clock(whole)?;
        let zone = word(2).filter(|zone| {
            zone.len() == 5 && matches!(zone[0], b'+' | b'-') && number::<u32>(&zone[1..]).is_some()
        });
        return Some((2 + usize::from(zone.is_some()), time::seconds(day, at)));
    }
    let is_day = |text: &[u8]| {
        let text = text.strip_suffix(b".").unwrap_or(text);
        (text.len() <= 2)
            .then(|| number::<i64>(text))
            .flatten()
            .filter(|day| (1..=31).contains(day))
    };
    // "Dec 24", or "24 Dec" in other languages; a month is a word.
    let (name, day) = match (is_day(first), is_day(word(1)?)) {
        (None, Some(day)) => (first, day),
        (Some(day), None) => (word(1)?, day),
        _ => return None,
    };
    if name.len() > 24 || name.iter().any(u8::is_ascii_digit) {
        return None;
    }
    let month = month(name);
    let last = word(2)?;
    if let Some(at) = clock(last) {
        return Some((3, month.and_then(|month| recent(month, day, at, now))));
    }
    if last.len() != 4 {
        return None;
    }
    let year = number(last)?;
    Some((
        3,
        month.and_then(|month| time::seconds((year, month, day), (0, 0, 0))),
    ))
}

/// A line of `ls -l`: type and permissions, link count, owner, group (or
/// only one of them, or names with spaces), size or device numbers, date,
/// name.
fn parse_unix(line: &[u8], now: i64) -> Option<Line> {
    let kind = *line.first()?;
    if !b"-dlbcpsDCMnP?".contains(&kind) {
        return None;
    }
    let mode = mode_of(line.get(1..10)?)?;
    // An ACL or label mark may follow, and then a space.
    let after = line.get(10..)?;
    let after = match after.first()? {
        b'+' | b'.' | b'@' => &after[1..],
        _ => after,
    };
    let offset = line.len() - after.len();
    if after.first() != Some(&b' ') {
        // A link count that grew into the permissions.
        if !after.first()?.is_ascii_digit() {
            return None;
        }
    }
    let words = words(after);
    // The date is the first one with a size right before it.
    let (index, length, modified) = (1..words.len()).find_map(|index| {
        let size = words[index - 1].text;
        if !size.iter().all(u8::is_ascii_digit) {
            return None;
        }
        date(&words, index, now).map(|(length, modified)| (index, length, modified))
    })?;
    let end = offset + words[index + length - 1].end;
    // One space, then the name, which may start with spaces itself.
    let name = line.get(end + 1..).filter(|name| !name.is_empty())?;
    let device = index >= 2 && words[index - 2].text.ends_with(b",");
    let mut entry = Listed::new(name, Kind::File);
    entry.mode = Some(mode);
    entry.modified = modified;
    let owners = index - 1 - usize::from(device);
    if owners == 3 {
        entry.uid = number(words[1].text);
        entry.gid = number(words[2].text);
    }
    match kind {
        b'd' => entry.kind = Kind::Dir,
        b'l' => {
            let arrow = name
                .windows(4)
                .position(|part| part == b" -> ")
                .filter(|at| *at > 0);
            entry.kind = Kind::Link(match arrow {
                Some(at) => {
                    entry.name = name[..at].to_vec();
                    name[at + 4..].to_vec()
                }
                None => Vec::new(),
            });
        }
        b'-' if !device => entry.size = Some(number(words[index - 1].text)?),
        _ => entry.kind = Kind::Special,
    }
    Some(entry_or_itself(entry))
}

/// A line of IIS and other Windows servers: `12-24-26  02:36PM  <DIR>  name`.
fn parse_windows(line: &[u8]) -> Option<Line> {
    let words = words(line);
    let (date, clock_word) = (words.first()?.text, words.get(1)?.text);
    let separator = *date.iter().find(|byte| !byte.is_ascii_digit())?;
    if !matches!(separator, b'-' | b'/' | b'.') {
        return None;
    }
    let mut parts = date.split(|byte| *byte == separator);
    let (a, b, c) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let day = if a.len() == 4 {
        (number::<i64>(a)?, number(b)?, number(c)?)
    } else {
        let year = number::<i64>(c)?;
        let year = match c.len() {
            2 if year < 70 => 2000 + year,
            2 => 1900 + year,
            4 => year,
            _ => return None,
        };
        // IIS writes month-day-year; servers that use dots write day.month.
        match separator {
            b'.' => (year, number(b)?, number(a)?),
            _ => (year, number(a)?, number(b)?),
        }
    };
    let lower = clock_word.to_ascii_lowercase();
    let mut at = 1;
    let half = match lower.as_slice() {
        text if text.ends_with(b"am") || text.ends_with(b"pm") => Some(text[text.len() - 2]),
        _ => match words.get(2)?.text.to_ascii_lowercase().as_slice() {
            b"am" => Some(b'a'),
            b"pm" => Some(b'p'),
            _ => None,
        }
        .inspect(|_| at = 2),
    };
    let digits = lower
        .strip_suffix(b"am")
        .or_else(|| lower.strip_suffix(b"pm"))
        .unwrap_or(&lower);
    let (hour, minute, second) = clock(digits)?;
    let hour = match half {
        Some(b'a') if hour == 12 => 0,
        Some(b'p') if hour < 12 => hour + 12,
        _ => hour,
    };
    let modified = time::seconds(day, (hour, minute, second));
    let size = words.get(at + 1)?;
    let (kind, bytes) = match size.text.to_ascii_uppercase().as_slice() {
        b"<DIR>" => (Kind::Dir, None),
        b"<JUNCTION>" | b"<SYMLINKD>" | b"<SYMLINK>" => (Kind::Link(Vec::new()), None),
        // Some servers group the digits.
        text => {
            let digits: Vec<u8> = text.iter().copied().filter(|byte| *byte != b',').collect();
            (Kind::File, Some(number(&digits)?))
        }
    };
    // IIS pads what is not a number to the same column as a size (20 wide).
    let rest = &line[size.end..];
    let spaces = rest.iter().take_while(|byte| **byte == b' ').count();
    let name = match bytes {
        Some(_) => rest.get(1..)?,
        None => &rest[spaces.min(10)..],
    };
    if spaces == 0 || name.is_empty() {
        return None;
    }
    let mut entry = Listed::new(name, kind);
    entry.size = bytes;
    entry.modified = modified;
    if let Kind::Link(target) = &mut entry.kind
        && let Some(open) = name.windows(2).position(|part| part == b" [")
        && name.ends_with(b"]")
    {
        *target = name[open + 2..name.len() - 1].to_vec();
        entry.name.truncate(open);
    }
    Some(entry_or_itself(entry))
}

fn entry_or_itself(entry: Listed) -> Line {
    if entry.name == b"." || entry.name == b".." {
        Line::Itself
    } else {
        Line::Entry(entry)
    }
}

/// `total 12`, in any language.
fn is_total(line: &[u8]) -> bool {
    let words = words(line);
    match words.as_slice() {
        [word, count] => {
            let word = word.text.strip_suffix(b":").unwrap_or(word.text);
            !word.iter().any(u8::is_ascii_digit)
                && count
                    .text
                    .iter()
                    .all(|byte| byte.is_ascii_digit() || b".,KMGT".contains(byte))
        }
        _ => false,
    }
}

/// A line of `LIST`. `first`: nothing came before it.
pub(crate) fn parse_list(line: &[u8], first: bool, now: i64) -> Option<Line> {
    if line.iter().all(|byte| *byte == b' ') {
        return Some(Line::Nothing);
    }
    parse_unix(line, now)
        .or_else(|| parse_windows(line))
        .or_else(|| (first && is_total(line)).then_some(Line::Nothing))
}

/// How the lines of a listing are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Facts,
    List {
        /// Seconds since 1970, for dates without a year.
        now: i64,
    },
}

/// Collects a listing from the pieces it arrives in.
#[derive(Debug)]
pub(crate) struct ListingReader {
    format: Format,
    line: Vec<u8>,
    bytes: usize,
    first: bool,
    /// `.` or `..` was listed.
    pub(crate) saw_itself: bool,
    pub(crate) entries: Vec<Listed>,
}

impl ListingReader {
    pub(crate) fn new(format: Format) -> Self {
        Self {
            format,
            line: Vec::new(),
            bytes: 0,
            first: true,
            saw_itself: false,
            entries: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, data: &[u8]) -> Result<(), BadListing> {
        self.bytes = self.bytes.saturating_add(data.len());
        if self.bytes > MAX_BYTES {
            return Err(BadListing::TooBig);
        }
        for piece in data.split_inclusive(|byte| *byte == b'\n') {
            self.line.extend_from_slice(piece);
            if self.line.len() > MAX_LINE {
                return Err(BadListing::Line(crate::reply::clean(&self.line)));
            }
            if piece.ends_with(b"\n") {
                self.take_line()?;
            }
        }
        Ok(())
    }

    /// The end of the listing: a last line without a line end counts.
    pub(crate) fn finish(&mut self) -> Result<(), BadListing> {
        self.take_line()
    }

    fn take_line(&mut self) -> Result<(), BadListing> {
        let mut line = std::mem::take(&mut self.line);
        if line.ends_with(b"\n") {
            line.pop();
        }
        while line.ends_with(b"\r") {
            line.pop();
        }
        let parsed = match self.format {
            Format::Facts => parse_facts(&line),
            Format::List { now } => parse_list(&line, self.first, now),
        };
        match parsed {
            None => return Err(BadListing::Line(crate::reply::clean(&line))),
            Some(Line::Nothing) => {}
            Some(Line::Itself) => self.saw_itself = true,
            // `type=dir; .` in a listing of `MLSD`.
            Some(Line::Entry(entry))
                if entry.kind == Kind::Dir && (entry.name == b"." || entry.name == b"..") =>
            {
                self.saw_itself = true;
            }
            Some(Line::Entry(entry)) => {
                if !valid_name(&entry.name) {
                    return Err(BadListing::Name(crate::reply::clean(&entry.name)));
                }
                if self.entries.len() >= MAX_ENTRIES {
                    return Err(BadListing::TooBig);
                }
                self.entries.push(entry);
            }
        }
        if !line.is_empty() {
            self.first = false;
        }
        // The next line needs no new memory.
        line.clear();
        self.line = line;
        Ok(())
    }
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;
