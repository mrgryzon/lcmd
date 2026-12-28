//! Which files are logs when the extension does not say: rotated names
//! (`app.log-20240305`, `access_log.1`), files under `/var/log`, and, for a
//! file without an extension, a first line that can only be a log's.

use super::super::scan::{is_ws, skip_ws};
use super::time::{self, Stamp};
use super::{formats, level, web};

/// Whether `path` names a log: a rotated log, a web server's `..._log`, or a
/// file without an extension under `/var/log`.
pub(crate) fn by_name(path: &str, known: &[&str]) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = name.to_ascii_lowercase();
    let base = unrotated(&name);
    let rotated = base.len() < name.len();
    let server = ["access_log", "error_log"].iter().any(|suffix| {
        base.strip_suffix(suffix)
            .is_some_and(|front| front.is_empty() || front.ends_with(['-', '_', '.']))
    });
    server
        // The name is in lower case already.
        || (rotated && base.rsplit_once('.').is_some_and(|(_, end)| end == "log"))
        || (rotated && known.iter().any(|file| file.eq_ignore_ascii_case(base)))
        || (path.starts_with("/var/log/") && !base.contains('.'))
}

/// The name without the suffixes that log rotation adds.
fn unrotated(mut name: &str) -> &str {
    for _ in 0..3 {
        let Some(at) = name.rfind(['.', '-', '_']) else {
            break;
        };
        let (stem, suffix) = name.split_at(at);
        let separator = suffix.as_bytes()[0];
        let suffix = &suffix[1..];
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let next = if (separator == b'.' && suffix.len() <= 3 && digits(suffix))
            || (separator != b'_'
                && suffix.len() == 8
                && suffix.starts_with("20")
                && digits(suffix))
            || (separator == b'.' && matches!(suffix, "old" | "bak"))
        {
            Some(stem)
        } else if name.len() > 11 {
            // `.2024-03-05`, `-2024-03-05`, `_2024-03-05`.
            let cut = name.len() - 11;
            name.get(cut..).and_then(|date| {
                let bytes = date.as_bytes();
                (matches!(bytes[0], b'.' | b'-' | b'_')
                    && time::timestamp(bytes, 1) == Some((11, Stamp::Plain))
                    && bytes[5] == b'-')
                    .then(|| &name[..cut])
            })
        } else {
            None
        };
        match next {
            Some(next) if !next.is_empty() => name = next,
            _ => break,
        }
    }
    name
}

/// Whether the content of a file with this path may name its format: only
/// without an extension (rotation aside), or for `.out`.
pub(crate) fn may_sniff(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = name.to_ascii_lowercase();
    let base = unrotated(&name);
    // A hidden file's name starts with a dot, which is no extension.
    let base = base.strip_prefix('.').unwrap_or(base);
    base.rsplit_once('.').is_none_or(|(_, end)| end == "out")
}

/// Whether the first line of a file can only be a line of a log.
pub(crate) fn first_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let bytes = &bytes[..bytes.len().min(512)];
    let mut spans = Vec::new();
    let mut sink = super::Sink::new(&mut spans);
    // An access log: a client, a date and a request.
    if web::client(bytes, &mut sink).is_some() {
        return find(bytes, b"] \"").is_some() && find(bytes, b" HTTP/").is_some();
    }
    // A syslog priority followed by a version or a date.
    if formats::priority(bytes, 0, &mut sink).is_some() {
        let after = bytes.iter().position(|&byte| byte == b'>').unwrap_or(0) + 1;
        return time::timestamp(bytes, after).is_some()
            || bytes.get(after..after + 2) == Some(b"1 ");
    }
    if bytes.starts_with(b"#Software: Microsoft Internet Information Services")
        || bytes.starts_with(b"#Fields: date time ")
        || (bytes.starts_with(b"type=") && find(bytes, b" msg=audit(").is_some())
        || bytes.starts_with(b"-- Logs begin at ")
        || bytes.starts_with(b"-- Journal begins at ")
    {
        return true;
    }
    // The kernel's `[    0.000000] `.
    if bytes.starts_with(b"[    0.000000] ") {
        return true;
    }
    let from = usize::from(bytes.first() == Some(&b'['));
    let Some((stop, stamp)) = time::timestamp(bytes, from) else {
        return false;
    };
    let rest = &bytes[stop..];
    let rest = &rest[usize::from(rest.first() == Some(&b']'))..];
    let at = skip_ws(rest, 0);
    match stamp {
        // `Mar  5 10:15:32 host process[1]: `.
        Stamp::Syslog => {
            let mut words = rest[at..].split(|&byte| is_ws(byte));
            words.next().is_some_and(|host| !host.is_empty())
                && words.next().is_some_and(|process| process.ends_with(b":"))
        }
        // A date and time, then a level.
        Stamp::Iso | Stamp::Dated => {
            let rest = &rest[at..];
            let rest = &rest[usize::from(rest.first() == Some(&b'['))..];
            let word = rest
                .iter()
                .take_while(|byte| byte.is_ascii_alphabetic())
                .count();
            let word = &rest[..word];
            word.first().is_some_and(u8::is_ascii_uppercase) && level::any_case(word).is_some()
                || (rest.len() > word.len()
                    && level::level_of(word, rest[word.len()] == b']').is_some())
        }
        Stamp::Plain => false,
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
