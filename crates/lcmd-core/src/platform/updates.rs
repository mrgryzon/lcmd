//! Whether a newer release of lcmd exists: what GitHub is asked, what of its
//! answer counts and when the next automatic check is due. No network here:
//! the request is `lcmd_cloud::releases`, the rest of the app renders.
//!
//! The answer is data of another system. Only the version (checked
//! character by character) and the date are taken from it; the address of a
//! release page is made from our own constant and that version.

use std::cmp::Ordering;

use serde::Deserialize;

use crate::UpdateChannel;
use crate::i18n::{Fill, gettext};

/// The releases of lcmd in GitHub's public API.
pub const RELEASES_API: &str = "https://api.github.com/repos/mrgryzon/lcmd/releases";
/// The most of an answer that is read.
pub const MAX_ANSWER: usize = 1024 * 1024;
/// How many releases the preview channel asks for: more would not fit into
/// [`MAX_ANSWER`], and the newest of all is among the latest few.
const LISTED: u32 = 10;
/// The time between two automatic checks, in seconds.
pub const INTERVAL: u64 = 24 * 60 * 60;
/// The longest version taken from an answer.
const LONGEST_VERSION: usize = 64;

/// Why a check gave no result.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    #[error(
        "{}",
        gettext("GitHub cannot be reached. Check the network connection.")
    )]
    Unreachable(
        /// What the system says, for the log.
        String,
    ),
    #[error("{}", gettext("GitHub did not answer in time."))]
    TimedOut,
    #[error(
        "{}",
        gettext(
            "GitHub has received too many requests from your network address. Try again later."
        )
    )]
    RateLimited,
    #[error("{}", gettext("GitHub answered with error {status}.").fill(&[("status", &.0)]))]
    Status(u16),
    #[error("{}", gettext("The answer from GitHub could not be read."))]
    BadAnswer,
}

/// The address a check of `channel` asks: for the stable channel GitHub's
/// newest release that is no prerelease, for the preview channel the list of
/// the latest releases.
#[must_use]
pub fn request_url(base: &str, channel: UpdateChannel) -> String {
    match channel {
        UpdateChannel::Preview => format!("{base}?per_page={LISTED}"),
        UpdateChannel::Stable | UpdateChannel::Unset => format!("{base}/latest"),
    }
}

/// A release newer than the running program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Without the `v` of the tag.
    pub version: String,
    /// The day it was published, `YYYY-MM-DD`.
    pub date: Option<String>,
}

impl Release {
    /// The page of the release on GitHub, with its notes and packages.
    #[must_use]
    pub fn page(&self) -> String {
        format!(
            "{}/releases/tag/v{}",
            env!("CARGO_PKG_REPOSITORY"),
            self.version
        )
    }
}

/// A version after Semantic Versioning 2.0, without build metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    numbers: [u64; 3],
    /// Empty for a final version.
    prerelease: Vec<Identifier>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    // Numbers come before words.
    Number(u64),
    Word(String),
}

impl Version {
    /// `None` for a text that is no version.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > LONGEST_VERSION {
            return None;
        }
        let (numbers, prerelease) = match text.split_once('-') {
            Some((numbers, rest)) => (numbers, Some(rest)),
            None => (text, None),
        };
        let mut parts = numbers.split('.');
        let numbers = [
            number(parts.next()?)?,
            number(parts.next()?)?,
            number(parts.next()?)?,
        ];
        if parts.next().is_some() {
            return None;
        }
        let prerelease = match prerelease {
            Some(rest) => rest.split('.').map(identifier).collect::<Option<_>>()?,
            None => Vec::new(),
        };
        Some(Self {
            numbers,
            prerelease,
        })
    }

    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }
}

fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let leading_zero = text.len() > 1 && text.starts_with('0');
    if digits && !leading_zero {
        text.parse().ok()
    } else {
        None
    }
}

fn identifier(text: &str) -> Option<Identifier> {
    if text.is_empty()
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        number(text).map(Identifier::Number)
    } else {
        Some(Identifier::Word(text.to_owned()))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers).then_with(|| {
            match (self.is_prerelease(), other.is_prerelease()) {
                (false, false) => Ordering::Equal,
                (false, true) => Ordering::Greater,
                (true, false) => Ordering::Less,
                (true, true) => self.prerelease.cmp(&other.prerelease),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Deserialize)]
struct Listed {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Answer {
    Many(Vec<Listed>),
    One(Box<Listed>),
}

/// The newest release of `channel` in GitHub's `answer` (one release or a
/// list of them) that is newer than `current`. Drafts and tags that are no
/// version are left out; the stable channel also leaves out prereleases.
///
/// # Errors
/// [`CheckError::BadAnswer`] for an answer too large or not of that shape.
pub fn newer_release(
    answer: &[u8],
    channel: UpdateChannel,
    current: &str,
) -> Result<Option<Release>, CheckError> {
    if answer.len() > MAX_ANSWER {
        return Err(CheckError::BadAnswer);
    }
    let listed = match serde_json::from_slice(answer) {
        Ok(Answer::Many(listed)) => listed,
        Ok(Answer::One(one)) => vec![*one],
        Err(_) => return Err(CheckError::BadAnswer),
    };
    let current = Version::parse(current);
    Ok(listed
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let text = release.tag_name.strip_prefix('v')?;
            let version = Version::parse(text)?;
            let preview = release.prerelease || version.is_prerelease();
            if preview && channel != UpdateChannel::Preview {
                return None;
            }
            let found = Release {
                version: text.to_owned(),
                date: release.published_at.as_deref().and_then(day),
            };
            Some((version, found))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .filter(|(version, _)| current.as_ref().is_some_and(|current| version > current))
        .map(|(_, release)| release))
}

/// The result of a check: `answer` to the request of `channel`. GitHub has
/// no "latest" release (404) while there are only prereleases.
///
/// # Errors
/// The failure of the request, or an unreadable answer.
pub fn outcome(
    answer: Result<Vec<u8>, CheckError>,
    channel: UpdateChannel,
    current: &str,
) -> Result<Option<Release>, CheckError> {
    match answer {
        Ok(answer) => newer_release(&answer, channel, current),
        Err(CheckError::Status(404)) if channel != UpdateChannel::Preview => Ok(None),
        Err(error) => Err(error),
    }
}

/// The `YYYY-MM-DD` a time of GitHub starts with.
fn day(time: &str) -> Option<String> {
    let day = time.get(..10)?;
    let fits = day.bytes().enumerate().all(|(at, byte)| match at {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    fits.then(|| day.to_owned())
}

/// Whether an automatic check is due at `now`, `last` being the time of the
/// last one (0: never), both in seconds since 1970. A time ahead of `now`
/// (the clock was set back) does not hold the check up.
#[must_use]
pub fn is_due(last: u64, now: u64) -> bool {
    last == 0 || last > now || now - last >= INTERVAL
}

/// The proxy Windows' settings name for `host`: `server` is `host:port` or
/// `http=…;https=…`, `bypass` the list of hosts reached directly (`;`
/// between them, `*` for any characters).
#[must_use]
pub fn proxy_from_settings(server: &str, bypass: &str, host: &str) -> Option<String> {
    if bypass
        .split(';')
        .any(|pattern| matches_host(pattern.trim(), host))
    {
        return None;
    }
    let server = if server.contains('=') {
        server
            .split(';')
            .find_map(|entry| entry.trim().strip_prefix("https="))?
    } else {
        server
    }
    .trim();
    if server.is_empty() {
        None
    } else if server.contains("://") {
        Some(server.to_owned())
    } else {
        Some(format!("http://{server}"))
    }
}

fn matches_host(pattern: &str, host: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let pattern = pattern.to_ascii_lowercase();
    let mut pieces = pattern.split('*');
    let Some(mut rest) = host.strip_prefix(pieces.next().unwrap_or_default()) else {
        return false;
    };
    let mut pieces = pieces.peekable();
    while let Some(piece) = pieces.next() {
        if pieces.peek().is_none() {
            return rest.ends_with(piece);
        }
        match rest.find(piece) {
            Some(at) => rest = &rest[at + piece.len()..],
            None => return false,
        }
    }
    rest.is_empty()
}

/// The proxy of the Windows settings for the check; `None` elsewhere, without
/// one, and when the environment names one (the request takes that itself).
/// Automatic configuration scripts are not read.
#[must_use]
pub fn system_proxy() -> Option<String> {
    #[cfg(windows)]
    {
        if ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return None;
        }
        let key = windows_registry::CURRENT_USER
            .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
            .ok()?;
        if key.get_u32("ProxyEnable").ok()? == 0 {
            return None;
        }
        proxy_from_settings(
            &key.get_string("ProxyServer").ok()?,
            &key.get_string("ProxyOverride").unwrap_or_default(),
            "api.github.com",
        )
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
#[path = "updates_tests.rs"]
mod tests;
