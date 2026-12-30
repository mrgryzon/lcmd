//! What lcmd and the helper tell each other.
//!
//! The request is binary, on the helper's standard input, so that a list of
//! thousands of files fits and every name arrives as it is (Windows names are
//! 16-bit units, not always valid Unicode). All numbers are little-endian:
//!
//! | Bytes | Meaning |
//! |---|---|
//! | 8 | [`MAGIC`] |
//! | 1 | 0: the menu of items, 1: the menu of the empty space of a folder |
//! | 8 | the window the point is relative to, 0 for "at the pointer" |
//! | 4 + 4 | the point, in physical pixels of that window's client area |
//! | 4 | number of paths |
//! | 4 + 2n | for each path: number of 16-bit units, then the units |
//!
//! The answers are lines of text on its standard output. Libraries of other
//! programs run in the helper and may print there as well, so each line begins
//! with a word of its own and anything else is ignored.

use std::io::{self, Read};

/// Begins every request. The last two characters are its version.
pub const MAGIC: &[u8; 8] = b"LCMDSM01";
/// Most paths of one request.
pub const MAX_PATHS: usize = 100_000;
/// Longest path Windows knows, in 16-bit units.
pub const MAX_PATH_UNITS: usize = 32_767;
/// Longest list of paths, in 16-bit units.
pub const MAX_UNITS: usize = 32 * 1024 * 1024;

/// Begins every line that is an answer.
const PREFIX: &str = "lcmd-shellmenu: ";
/// Longest line that is looked at.
const MAX_LINE: usize = 200;

/// Which menu is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The menu of the paths, which are in one folder.
    Items,
    /// The menu of the empty space of the one path, a folder.
    Background,
}

/// Where the menu opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Pointer,
    /// A point of the client area of a window, in physical pixels.
    Window {
        handle: i64,
        x: i32,
        y: i32,
    },
}

/// Why there is no system menu for a list of paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NoPaths,
    TooMany,
    /// Not a full path the shell reads as it is written, such as a name that
    /// ends in a dot: the shell would take the file named without it.
    Path,
    DifferentFolders,
}

/// A request that passed the checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    kind: Kind,
    anchor: Anchor,
    paths: Vec<Vec<u16>>,
}

impl Request {
    /// # Errors
    /// Why the system has no menu for `paths`.
    pub fn new(kind: Kind, anchor: Anchor, paths: Vec<Vec<u16>>) -> Result<Self, Refusal> {
        check(kind, &paths)?;
        Ok(Self {
            kind,
            anchor,
            paths,
        })
    }

    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    #[must_use]
    pub fn anchor(&self) -> Anchor {
        self.anchor
    }

    /// At least one; without the terminating zero.
    #[must_use]
    pub fn paths(&self) -> &[Vec<u16>] {
        &self.paths
    }

    /// The folder commands are started in: the one of the empty space, or the
    /// one that holds the items.
    #[must_use]
    pub fn folder(&self) -> &[u16] {
        let first = self.paths.first().map_or(&[][..], Vec::as_slice);
        match self.kind {
            Kind::Background => first,
            Kind::Items => split(first).map_or(first, |(folder, _)| folder),
        }
    }

    /// Whether the paths are on a network share or in a WSL distribution,
    /// which can take long to answer.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        self.paths
            .first()
            .is_some_and(|path| path.starts_with(&[BACKSLASH, BACKSLASH]))
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let units: usize = self.paths.iter().map(Vec::len).sum();
        let mut bytes = Vec::with_capacity(29 + 4 * self.paths.len() + 2 * units);
        bytes.extend_from_slice(MAGIC);
        bytes.push(match self.kind {
            Kind::Items => 0,
            Kind::Background => 1,
        });
        let (handle, x, y) = match self.anchor {
            Anchor::Pointer => (0, 0, 0),
            Anchor::Window { handle, x, y } => (handle, x, y),
        };
        bytes.extend_from_slice(&handle.to_le_bytes());
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.extend_from_slice(&y.to_le_bytes());
        // The checks keep both numbers far below the limit.
        let number = |length: usize| u32::try_from(length).unwrap_or(u32::MAX).to_le_bytes();
        bytes.extend_from_slice(&number(self.paths.len()));
        for path in &self.paths {
            bytes.extend_from_slice(&number(path.len()));
            for unit in path {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
        }
        bytes
    }

    /// Reads a request and checks it. Never reserves memory for more than
    /// arrived.
    ///
    /// # Errors
    /// The failure to read, or [`io::ErrorKind::InvalidData`] for anything that
    /// is not a request with paths a menu can be shown for.
    pub fn read(input: &mut impl Read) -> io::Result<Self> {
        if read_array::<8>(input)? != *MAGIC {
            return Err(invalid("not a request"));
        }
        let kind = match read_array::<1>(input)? {
            [0] => Kind::Items,
            [1] => Kind::Background,
            _ => return Err(invalid("unknown kind of menu")),
        };
        let handle = i64::from_le_bytes(read_array(input)?);
        let x = i32::from_le_bytes(read_array(input)?);
        let y = i32::from_le_bytes(read_array(input)?);
        let anchor = if handle == 0 {
            Anchor::Pointer
        } else {
            Anchor::Window { handle, x, y }
        };
        let count = read_length(input, MAX_PATHS)?;
        let mut paths = Vec::new();
        let mut left = MAX_UNITS;
        for _ in 0..count {
            let length = read_length(input, MAX_PATH_UNITS.min(left))?;
            left -= length;
            let mut bytes = vec![0; 2 * length];
            input.read_exact(&mut bytes)?;
            paths.push(
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes(*pair))
                    .collect(),
            );
        }
        Self::new(kind, anchor, paths)
            .map_err(|refusal| invalid(&format!("no menu for these paths: {refusal:?}")))
    }
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_owned())
}

fn read_array<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_length(input: &mut impl Read, most: usize) -> io::Result<usize> {
    usize::try_from(u32::from_le_bytes(read_array(input)?))
        .ok()
        .filter(|length| *length <= most)
        .ok_or_else(|| invalid("too long"))
}

/// `path` the way the shell takes it: `C:\\folder\\name` or
/// `\\\\server\\share\\name`, without the `\\\\?\\` prefix the shell does not know.
/// The names stay as they are, also those that are not valid Unicode; whether
/// they can be used is for [`Request::new`] to say. `None` for a path without a
/// drive or share.
#[cfg(windows)]
#[must_use]
pub fn path_units(path: &std::path::Path) -> Option<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Component, Prefix};

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return None;
    };
    let mut units = Vec::new();
    let is_drive = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            units.extend([u16::from(letter), COLON]);
            true
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            units.extend([BACKSLASH, BACKSLASH]);
            units.extend(server.encode_wide());
            units.push(BACKSLASH);
            units.extend(share.encode_wide());
            false
        }
        _ => return None,
    };
    // Not `C:name`, which is relative to a current folder.
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let mut is_root = true;
    for component in components {
        units.push(BACKSLASH);
        units.extend(component.as_os_str().encode_wide());
        is_root = false;
    }
    if is_drive && is_root {
        units.push(BACKSLASH);
    }
    Some(units)
}

/// For the tests of lcmd on other systems, which have no such menu: `path` as
/// if it were on drive C.
#[cfg(not(windows))]
#[must_use]
pub fn path_units(path: &std::path::Path) -> Option<Vec<u16>> {
    let text = path.to_str()?.strip_prefix('/')?.replace('/', "\\");
    Some(format!(r"C:\{text}").encode_utf16().collect())
}

const BACKSLASH: u16 = b'\\' as u16;
const COLON: u16 = b':' as u16;

fn check(kind: Kind, paths: &[Vec<u16>]) -> Result<(), Refusal> {
    let first = paths.first().ok_or(Refusal::NoPaths)?;
    if paths.len() > MAX_PATHS || paths.iter().map(Vec::len).sum::<usize>() > MAX_UNITS {
        return Err(Refusal::TooMany);
    }
    match kind {
        Kind::Background if paths.len() > 1 => Err(Refusal::DifferentFolders),
        Kind::Background => is_folder(first).then_some(()).ok_or(Refusal::Path),
        Kind::Items => {
            let (folder, _) = split(first).ok_or(Refusal::Path)?;
            if !is_folder(folder) {
                return Err(Refusal::Path);
            }
            for path in paths {
                let (other, name) = split(path).ok_or(Refusal::Path)?;
                if other != folder {
                    return Err(Refusal::DifferentFolders);
                }
                if !is_name(name) {
                    return Err(Refusal::Path);
                }
            }
            Ok(())
        }
    }
}

/// A path as its folder and its name. The root of a drive keeps its backslash
/// (`C:\`).
fn split(path: &[u16]) -> Option<(&[u16], &[u16])> {
    if path.len() > MAX_PATH_UNITS {
        return None;
    }
    let last = path.iter().rposition(|unit| *unit == BACKSLASH)?;
    let folder = if is_drive_root(&path[..=last]) {
        &path[..=last]
    } else {
        &path[..last]
    };
    Some((folder, &path[last + 1..]))
}

fn is_drive_root(path: &[u16]) -> bool {
    matches!(*path, [letter, COLON, BACKSLASH]
        if u8::try_from(letter).is_ok_and(|letter| letter.is_ascii_alphabetic()))
}

/// The root of a drive, a share, or a folder below one of them, written the
/// plain way: no `\\?\`, no `.` or `..`, no slash at the end.
fn is_folder(path: &[u16]) -> bool {
    if path.len() > MAX_PATH_UNITS {
        return false;
    }
    if path.len() >= 3 && is_drive_root(&path[..3]) {
        return path.len() == 3 || path[3..].split(|unit| *unit == BACKSLASH).all(is_name);
    }
    let [BACKSLASH, BACKSLASH, rest @ ..] = path else {
        return false;
    };
    // `\\?\` and `\\.\` do not pass, as "?" and "." are no names.
    let mut names = rest.split(|unit| *unit == BACKSLASH);
    names.by_ref().take(2).filter(|name| is_name(name)).count() == 2 && names.all(is_name)
}

/// Whether the shell reads `name` as it is written: Windows drops dots and
/// spaces at the end and gives the other characters a meaning of their own.
fn is_name(name: &[u16]) -> bool {
    let special = |unit: &u16| {
        *unit < 0x20 || u8::try_from(*unit).is_ok_and(|byte| b"<>:\"/\\|?*".contains(&byte))
    };
    !name.is_empty()
        && !name.iter().any(special)
        && !name
            .last()
            .is_some_and(|last| *last == u16::from(b'.') || *last == u16::from(b' '))
}

/// Why the helper could not do what it was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The request could not be read.
    Request,
    /// The shell does not find the files.
    Items,
    /// The shell made no menu.
    Menu,
    /// Windows did not let the helper have the keyboard; it closed the menu.
    Foreground,
    /// The chosen command reported an error (or the user cancelled it); its
    /// program has told the user what there is to tell.
    Command,
}

const TROUBLES: [(Trouble, &str); 5] = [
    (Trouble::Request, "request"),
    (Trouble::Items, "items"),
    (Trouble::Menu, "menu"),
    (Trouble::Foreground, "foreground"),
    (Trouble::Command, "command"),
];

/// An answer of the helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    /// The menu is on the screen.
    Shown,
    /// It was closed without a choice; the helper ends.
    Closed,
    /// A command was chosen and is about to run.
    Chosen,
    /// Nothing the command opened is left; the helper ends.
    Done,
    /// With the error code of Windows, 0 if there is none. The helper ends.
    Failed(Trouble, u32),
}

impl Message {
    /// The bytes to write, in one piece. The line break before the text ends
    /// what another library may have printed without one.
    #[must_use]
    pub fn encode(self) -> String {
        let text = match self {
            Self::Shown => "shown".to_owned(),
            Self::Closed => "closed".to_owned(),
            Self::Chosen => "chosen".to_owned(),
            Self::Done => "done".to_owned(),
            Self::Failed(trouble, code) => {
                let name = TROUBLES
                    .iter()
                    .find(|(known, _)| *known == trouble)
                    .map_or("", |(_, name)| name);
                format!("failed {name} {code:08x}")
            }
        };
        format!("\n{PREFIX}{text}\n")
    }

    /// The answer in `line`, or `None` for anything else.
    #[must_use]
    pub fn parse(line: &[u8]) -> Option<Self> {
        let line = std::str::from_utf8(line).ok()?.trim_end_matches('\r');
        let mut words = line.strip_prefix(PREFIX)?.split(' ');
        let message = match words.next()? {
            "shown" => Self::Shown,
            "closed" => Self::Closed,
            "chosen" => Self::Chosen,
            "done" => Self::Done,
            "failed" => {
                let name = words.next()?;
                let trouble = TROUBLES.iter().find(|(_, known)| *known == name)?.0;
                let code = words.next().filter(|code| code.len() <= 8)?;
                Self::Failed(trouble, u32::from_str_radix(code, 16).ok()?)
            }
            _ => return None,
        };
        words.next().is_none().then_some(message)
    }
}

/// Finds the answers in the output of the helper, whatever else is in it.
/// Keeps no more than the start of one line.
#[derive(Debug, Default)]
pub struct Messages {
    line: Vec<u8>,
    too_long: bool,
}

impl Messages {
    /// The answers completed by `bytes`.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Message> {
        let mut found = Vec::new();
        for byte in bytes {
            if *byte == b'\n' {
                if !self.too_long {
                    found.extend(Message::parse(&self.line));
                }
                self.line.clear();
                self.too_long = false;
            } else if self.line.len() < MAX_LINE {
                self.line.push(*byte);
            } else {
                self.too_long = true;
            }
        }
        found
    }
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
