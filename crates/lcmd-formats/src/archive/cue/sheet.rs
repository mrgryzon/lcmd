//! The CUE sheet parser: the text of a `.cue` file into its files, tracks and
//! indexes, checked for what the layout needs (at most [`MAX_TRACKS`] tracks in
//! ascending order, every track with an `INDEX 01`, index positions ascending
//! within each file, known track modes and file types). The sheet is hostile
//! input: its size is capped, lines are tokenised without allocating by declared
//! sizes, and every number is range-checked.
use std::borrow::Cow;

use crate::n_;

/// The largest CUE sheet read (real ones are a few kilobytes).
pub const MAX_SHEET_BYTES: u64 = 1024 * 1024;
/// The most tracks of a CD (track numbers 1 to 99).
pub const MAX_TRACKS: usize = 99;
/// The most `FILE` entries (one per track at most, in practice).
pub const MAX_FILES: usize = MAX_TRACKS;
/// Frames (sectors) per second of `mm:ss:ff` times.
pub const FRAMES_PER_SECOND: u64 = 75;
/// The longest title or performer kept, in bytes.
const MAX_TEXT_BYTES: usize = 512;
/// The most minutes of an `mm:ss:ff` time (DVD-sized BIN files go past 99).
const MAX_MINUTES: u64 = 9999;

/// How a track file stores its sectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileType {
    /// Raw sectors; audio in little-endian 16-bit samples.
    Binary,
    /// Raw sectors; audio in big-endian samples (swapped when read).
    Motorola,
    /// A RIFF WAVE file whose PCM data holds the audio sectors.
    Wave,
}

/// The mode of a track: what its sectors hold and how large they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackMode {
    /// CD audio, 2352-byte sectors of 16-bit stereo samples at 44.1 kHz.
    Audio,
    /// Karaoke CD+G: 2352 bytes of audio and 96 bytes of subcode per sector.
    Cdg,
    /// Mode 1 user data only (2048 bytes per sector, an `.iso` in fact).
    Mode1Cooked,
    /// Mode 1 raw sectors: sync, header, 2048 bytes of user data, EDC/ECC.
    Mode1Raw,
    /// Mode 2 Form 1 user data only (2048 bytes per sector).
    Mode2Cooked,
    /// Mode 2 sectors without sync and header: subheader, then user data.
    Mode2Sub,
    /// Mode 2 raw sectors (CD-ROM XA): sync, header, subheader, user data.
    Mode2Raw,
}

impl TrackMode {
    /// The mode of a `TRACK` line (ASCII case ignored); `None` for modes that
    /// cannot be read (`MODE2/2324`, the Form 2 payload only).
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_uppercase().as_str() {
            "AUDIO" => Self::Audio,
            "CDG" => Self::Cdg,
            "MODE1/2048" => Self::Mode1Cooked,
            "MODE1/2352" => Self::Mode1Raw,
            "MODE2/2048" => Self::Mode2Cooked,
            "MODE2/2336" | "CDI/2336" => Self::Mode2Sub,
            "MODE2/2352" | "CDI/2352" => Self::Mode2Raw,
            _ => return None,
        })
    }

    /// The size of a sector of this mode in the track file.
    pub fn sector_size(self) -> u64 {
        match self {
            Self::Audio | Self::Mode1Raw | Self::Mode2Raw => 2352,
            Self::Cdg => 2448,
            Self::Mode1Cooked | Self::Mode2Cooked => 2048,
            Self::Mode2Sub => 2336,
        }
    }

    /// Whether the track holds audio.
    pub fn is_audio(self) -> bool {
        matches!(self, Self::Audio | Self::Cdg)
    }

    /// Where the 2048 bytes of user data of a data sector start (Mode 2: Form 1).
    pub fn user_offset(self) -> u64 {
        match self {
            Self::Audio | Self::Cdg | Self::Mode1Cooked | Self::Mode2Cooked => 0,
            Self::Mode1Raw => 16,
            Self::Mode2Sub => 8,
            Self::Mode2Raw => 24,
        }
    }

    /// The mode as a CUE sheet writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Audio => "AUDIO",
            Self::Cdg => "CDG",
            Self::Mode1Cooked => "MODE1/2048",
            Self::Mode1Raw => "MODE1/2352",
            Self::Mode2Cooked => "MODE2/2048",
            Self::Mode2Sub => "MODE2/2336",
            Self::Mode2Raw => "MODE2/2352",
        }
    }
}

/// One `FILE` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueFile {
    /// The name as written (checked to be a plain name when opened).
    pub name: String,
    pub kind: FileType,
}

/// One `INDEX` line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CueIndex {
    pub number: u8,
    /// The `FILE` it is in (an index into [`CueSheet::files`]).
    pub file: usize,
    /// Its position in that file, in sectors.
    pub frame: u64,
}

/// One `TRACK`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueTrack {
    pub number: u8,
    pub mode: TrackMode,
    /// The indexes in ascending order; one of them is `INDEX 01`.
    pub indexes: Vec<CueIndex>,
    pub title: Option<String>,
    pub performer: Option<String>,
}

impl CueTrack {
    /// Its `INDEX 01`: where its data starts.
    pub fn start(&self) -> Option<CueIndex> {
        self.indexes.iter().copied().find(|index| index.number == 1)
    }
}

/// A parsed CUE sheet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CueSheet {
    pub files: Vec<CueFile>,
    pub tracks: Vec<CueTrack>,
    pub title: Option<String>,
    pub performer: Option<String>,
}

/// Why a sheet cannot be read (English, marked for translation).
pub type SheetError = Cow<'static, str>;

fn error(reason: &'static str) -> SheetError {
    Cow::Borrowed(reason)
}

/// The text of a sheet: UTF-8 (with or without a byte order mark), UTF-16 with a
/// byte order mark, else Windows-1252 (what most Windows rippers write).
pub fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding
            .decode_without_bom_handling(&bytes[bom..])
            .0
            .into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => encoding_rs::WINDOWS_1252
            .decode_without_bom_handling(bytes)
            .0
            .into_owned(),
    }
}

/// One token of a line: its text and whether it was quoted.
struct Token<'a> {
    text: &'a str,
    quoted: bool,
}

/// The tokens of `line`: words separated by white space, or text in double
/// quotes (no escapes, as CUE sheets have none).
fn tokens(line: &str) -> Result<Vec<Token<'_>>, SheetError> {
    let mut tokens = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted
                .find('"')
                .ok_or_else(|| error(n_!("a quote in the cue sheet is not closed")))?;
            tokens.push(Token {
                text: &quoted[..end],
                quoted: true,
            });
            rest = quoted[end + 1..].trim_start();
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            tokens.push(Token {
                text: &rest[..end],
                quoted: false,
            });
            rest = rest[end..].trim_start();
        }
    }
    Ok(tokens)
}

/// A `mm:ss:ff` time in frames.
fn parse_time(text: &str) -> Result<u64, SheetError> {
    let bad = || error(n_!("the cue sheet has an invalid time"));
    let mut parts = text.split(':');
    let mut number = |max: u64| -> Result<u64, SheetError> {
        let part = parts.next().ok_or_else(bad)?;
        if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let value: u64 = part.parse().map_err(|_| bad())?;
        if value > max {
            return Err(bad());
        }
        Ok(value)
    };
    let minutes = number(MAX_MINUTES)?;
    let seconds = number(59)?;
    let frames = number(FRAMES_PER_SECOND - 1)?;
    if parts.next().is_some() {
        return Err(bad());
    }
    Ok((minutes * 60 + seconds) * FRAMES_PER_SECOND + frames)
}

/// A number of one or two digits (track and index numbers).
fn parse_number(text: &str, min: u8, max: u8) -> Option<u8> {
    if text.is_empty() || text.len() > 2 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u8 = text.parse().ok()?;
    (min..=max).contains(&value).then_some(value)
}

/// The text of a `TITLE` or `PERFORMER` line: control characters dropped,
/// at most [`MAX_TEXT_BYTES`].
fn text_value(tokens: &[Token<'_>]) -> Option<String> {
    let joined = tokens
        .iter()
        .map(|token| token.text)
        .collect::<Vec<_>>()
        .join(" ");
    let mut text: String = joined.chars().filter(|c| !c.is_control()).collect();
    if text.len() > MAX_TEXT_BYTES {
        let mut end = MAX_TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Parses and checks the sheet `bytes` (at most [`MAX_SHEET_BYTES`]).
pub fn parse(bytes: &[u8]) -> Result<CueSheet, SheetError> {
    if bytes.len() as u64 > MAX_SHEET_BYTES {
        return Err(error(n_!("the cue sheet is too large")));
    }
    let text = decode(bytes);
    let mut sheet = CueSheet::default();
    // The last index position in each file, to keep them ascending.
    let mut last_frame: Vec<Option<u64>> = Vec::new();
    for line in text.lines() {
        let tokens = tokens(line)?;
        let Some((command, arguments)) = tokens.split_first() else {
            continue;
        };
        if command.quoted {
            return Err(error(n_!("the cue sheet has an invalid line")));
        }
        match command.text.to_ascii_uppercase().as_str() {
            "FILE" => {
                let [names @ .., kind] = arguments else {
                    return Err(error(n_!("a FILE line of the cue sheet is incomplete")));
                };
                if names.is_empty() {
                    return Err(error(n_!("a FILE line of the cue sheet is incomplete")));
                }
                let kind = match kind.text.to_ascii_uppercase().as_str() {
                    "BINARY" => FileType::Binary,
                    "MOTOROLA" => FileType::Motorola,
                    "WAVE" => FileType::Wave,
                    _ => {
                        return Err(error(n_!(
                            "the cue sheet refers to compressed audio files (MP3, FLAC, AIFF), which cannot be read"
                        )));
                    }
                };
                // Unquoted names with spaces are written by some tools.
                let name = names
                    .iter()
                    .map(|token| token.text)
                    .collect::<Vec<_>>()
                    .join(" ");
                if sheet.files.len() >= MAX_FILES {
                    return Err(error(n_!("the cue sheet has too many files")));
                }
                sheet.files.push(CueFile { name, kind });
                last_frame.push(None);
            }
            "TRACK" => {
                let [number, mode] = arguments else {
                    return Err(error(n_!("a TRACK line of the cue sheet is invalid")));
                };
                if sheet.files.is_empty() {
                    return Err(error(n_!(
                        "the cue sheet has a track before its first file"
                    )));
                }
                if sheet.tracks.len() >= MAX_TRACKS {
                    return Err(error(n_!("the cue sheet has too many tracks")));
                }
                let number = parse_number(number.text, 1, 99)
                    .ok_or_else(|| error(n_!("a TRACK line of the cue sheet is invalid")))?;
                if sheet
                    .tracks
                    .last()
                    .is_some_and(|last| last.number >= number)
                {
                    return Err(error(n_!("the tracks of the cue sheet are not in order")));
                }
                if let Some(last) = sheet.tracks.last()
                    && last.start().is_none()
                {
                    return Err(error(n_!("a track of the cue sheet has no INDEX 01")));
                }
                let mode = TrackMode::parse(mode.text).ok_or_else(|| {
                    error(n_!("the cue sheet has a track mode that cannot be read"))
                })?;
                sheet.tracks.push(CueTrack {
                    number,
                    mode,
                    indexes: Vec::new(),
                    title: None,
                    performer: None,
                });
            }
            "INDEX" => {
                let [number, time] = arguments else {
                    return Err(error(n_!("an INDEX line of the cue sheet is invalid")));
                };
                let file = sheet.files.len().checked_sub(1);
                let (Some(track), Some(file)) = (sheet.tracks.last_mut(), file) else {
                    return Err(error(n_!("the cue sheet has an index outside a track")));
                };
                let number = parse_number(number.text, 0, 99)
                    .ok_or_else(|| error(n_!("an INDEX line of the cue sheet is invalid")))?;
                let frame = parse_time(time.text)?;
                if track
                    .indexes
                    .last()
                    .map_or(number > 1, |last| last.number >= number)
                {
                    return Err(error(n_!("the indexes of a track are not in order")));
                }
                let last = last_frame
                    .get_mut(file)
                    .ok_or_else(|| error(n_!("an INDEX line of the cue sheet is invalid")))?;
                if last.is_some_and(|last| frame <= last) {
                    return Err(error(n_!(
                        "the index positions of the cue sheet overlap or go backwards"
                    )));
                }
                *last = Some(frame);
                track.indexes.push(CueIndex {
                    number,
                    file,
                    frame,
                });
            }
            "PREGAP" | "POSTGAP" => {
                // Silence that is not in the files: checked, not needed.
                let [time] = arguments else {
                    return Err(error(n_!("the cue sheet has an invalid time")));
                };
                parse_time(time.text)?;
                if sheet.tracks.is_empty() {
                    return Err(error(n_!("the cue sheet has a gap outside a track")));
                }
            }
            "TITLE" | "PERFORMER" => {
                let value = text_value(arguments);
                let is_title = command.text.eq_ignore_ascii_case("TITLE");
                let slot = match sheet.tracks.last_mut() {
                    Some(track) if is_title => &mut track.title,
                    Some(track) => &mut track.performer,
                    None if is_title => &mut sheet.title,
                    None => &mut sheet.performer,
                };
                *slot = value;
            }
            // Comments, CD-Text and flags: not needed to read the tracks.
            _ => {}
        }
    }
    if sheet.tracks.is_empty() {
        return Err(error(n_!("the cue sheet has no tracks")));
    }
    if sheet.tracks.iter().any(|track| track.start().is_none()) {
        return Err(error(n_!("a track of the cue sheet has no INDEX 01")));
    }
    Ok(sheet)
}

/// Whether `head` (the first bytes of a `.cue` file) looks like a CUE sheet: a
/// `FILE` line, and a `TRACK` line too when `head` is the whole file.
pub fn plausible(head: &[u8], whole: bool) -> bool {
    let text = decode(head);
    let starts = |keyword: &str| {
        text.lines().any(|line| {
            let line = line.trim_start();
            line.len() > keyword.len()
                && line.as_bytes()[..keyword.len()].eq_ignore_ascii_case(keyword.as_bytes())
                && line.as_bytes()[keyword.len()].is_ascii_whitespace()
        })
    };
    starts("FILE") && (!whole || starts("TRACK"))
}
