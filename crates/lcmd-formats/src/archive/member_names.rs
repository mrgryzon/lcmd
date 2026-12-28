//! Member names of archives made safe: every name an archive stores becomes a
//! relative path of plain components, the only form in which a name is ever
//! shown, looked up or written out.
//!
//! This is the safety model for names: nothing writes under a raw archive
//! name. [`normalize`] turns the bytes an archive stores into such a path
//! (the index of the archive browser and Unpack call it for every member, in
//! archive order, through [`MemberNames`], so both see the same names), and
//! Unpack and copying only ever join these paths to the folder the user chose,
//! still behind the checks of `ops/archive/extract.rs` (`ensure_safe_parent`,
//! `symlink_target_safe`, the size limits).
//!
//! The rules:
//!
//! * Only `/` separates components. `\` and `:` are ordinary characters on
//!   Unix; on Windows they and the other characters Windows does not allow are
//!   mapped to look-alikes ([`windows_component`]).
//! * A leading `/` (any number of them) and a drive (`C:/`) are dropped, as
//!   GNU tar does; so are empty and `.` components.
//! * `..` is resolved within the archive (`a/../b` is `b`). A name that would
//!   climb out of the archive is placed under the folder
//!   [`outside_folder_name`] ("(outside the archive)") with the rest of its
//!   components: never resolved against a real file system.
//! * Names that are not UTF-8 keep their bytes on Unix (they are written out
//!   as stored); elsewhere each byte that is not UTF-8 becomes `%XX` (and `%`
//!   of such a name `%25`).
//! * Names with NUL or longer than [`MAX_NAME_BYTES`] cannot be represented:
//!   the member is skipped ([`NameRefusal`]), not the archive.
//! * Two members that end up at the same path stay apart: the later one gets
//!   a suffix (` (2)`, before the extension of a file), and a file never
//!   becomes a folder or the reverse. Only a TAR member stored again under the
//!   same name replaces the earlier one, as `tar` itself does
//!   ([`MemberNames::replacing`]).
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use crate::vfs::{WINDOWS_FORBIDDEN_CHARS, WINDOWS_RESERVED_NAMES};

/// The longest member name kept (the `PATH_MAX` of Linux).
pub const MAX_NAME_BYTES: usize = 4096;

/// How many renamed and skipped members a [`NameReport`] lists by name (all
/// are counted).
pub const MAX_REPORTED_NAMES: usize = 1000;

/// Why a member is skipped: its name cannot be represented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRefusal {
    /// The name holds a NUL byte.
    Nul,
    /// The name is longer than [`MAX_NAME_BYTES`].
    TooLong,
    /// Nothing is left of the name of a file (`/`, `.`, empty).
    Empty,
}

impl NameRefusal {
    /// The reason, translated.
    pub fn text(self) -> String {
        match self {
            // Translators: why a member of an archive is skipped.
            Self::Nul => crate::i18n::gettext("the name contains a NUL character"),
            // Translators: why a member of an archive is skipped.
            Self::TooLong => crate::i18n::gettext("the name is longer than 4096 bytes"),
            // Translators: why a member of an archive is skipped.
            Self::Empty => crate::i18n::gettext("the name is empty"),
        }
    }
}

/// A member name made safe ([`normalize`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Normalized {
    /// Relative, every component [`Component::Normal`]; empty for the root.
    pub path: PathBuf,
    /// The path differs from the stored name by more than dropped `.` and
    /// empty components: a root or drive was dropped, `..` resolved, a
    /// character mapped or bytes escaped.
    pub changed: bool,
}

/// The name of the folder that holds members whose names climb out of the
/// archive (`../x`), translated. Falls back to the English name when the
/// translation would not be one plain component.
pub fn outside_folder_name() -> String {
    const ENGLISH: &str = "(outside the archive)";
    // Translators: a folder lcmd shows inside an archive for members whose
    // names point outside the archive (such as "../../etc/passwd"). Keep the
    // parentheses, so it cannot be mistaken for a folder of the archive.
    let name = crate::i18n::gettext("(outside the archive)");
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && name.len() <= 255;
    if plain { name } else { ENGLISH.to_owned() }
}

/// Makes the member name `raw` (bytes as the archive stores them) safe, as
/// for this system (`windows` true on Windows; tests pass both). See the
/// module documentation for the rules.
pub fn normalize(raw: &[u8], windows: bool) -> Result<Normalized, NameRefusal> {
    normalize_with(raw, windows, &outside_folder_name())
}

fn normalize_with(raw: &[u8], windows: bool, outside: &str) -> Result<Normalized, NameRefusal> {
    if raw.len() > MAX_NAME_BYTES {
        return Err(NameRefusal::TooLong);
    }
    if raw.contains(&0) {
        return Err(NameRefusal::Nul);
    }
    let mut changed = false;
    let mut rest = raw;
    // A drive of a Windows-made archive (`C:/x`, `C:`).
    if rest.len() >= 2
        && rest[0].is_ascii_alphabetic()
        && rest[1] == b':'
        && (rest.len() == 2 || rest[2] == b'/')
    {
        rest = &rest[2..];
        changed = true;
    }
    if rest.first() == Some(&b'/') {
        changed = true;
    }
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut escaped = false;
    for part in rest.split(|&byte| byte == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                changed = true;
                if parts.pop().is_none() {
                    escaped = true;
                }
            }
            _ => parts.push(part),
        }
    }
    let mut path = PathBuf::new();
    if escaped {
        let (name, mapped) = component(outside.as_bytes(), windows);
        changed |= mapped;
        path.push(name);
    }
    for part in parts {
        let (name, mapped) = component(part, windows);
        changed |= mapped;
        path.push(name);
    }
    Ok(Normalized { path, changed })
}

/// One component (no `/`, no NUL, not empty, `.` or `..`) as a name of this
/// system, and whether it had to change.
fn component(part: &[u8], windows: bool) -> (OsString, bool) {
    #[cfg(unix)]
    if !windows {
        use std::os::unix::ffi::OsStringExt;
        return (OsString::from_vec(part.to_vec()), false);
    }
    let (text, escaped) = match std::str::from_utf8(part) {
        Ok(text) => (Cow::Borrowed(text), false),
        Err(_) => (Cow::Owned(escape_invalid(part)), true),
    };
    if !windows {
        return (OsString::from(text.into_owned()), escaped);
    }
    let mapped = windows_component(&text);
    let changed = escaped || matches!(mapped, Cow::Owned(_));
    (OsString::from(mapped.into_owned()), changed)
}

/// `bytes` (not UTF-8) as text: each byte of an invalid sequence as `%XX`,
/// and `%` as `%25`, so the escape can be undone.
fn escape_invalid(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch == '%' {
                out.push_str("%25");
            } else {
                out.push(ch);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The stored name `raw` as text for people: bytes that are not UTF-8 as
/// `\xNN` (the "Name in archive" of a member's properties).
pub fn display_raw(raw: &[u8]) -> String {
    let mut out = String::new();
    for chunk in raw.utf8_chunks() {
        out.push_str(chunk.valid());
        for byte in chunk.invalid() {
            let _ = write!(out, "\\x{byte:02X}");
        }
    }
    out
}

/// One name as Windows can store it: the characters Windows does not allow
/// (`<>:"/\|?*`, U+0001–U+001F) become the full-width look-alikes and control
/// pictures rclone uses (`:` → `：` U+FF1A, `?` → `？` U+FF1F, U+0001 → `␁`
/// U+2401, …), a trailing space `␠` (U+2420) and a trailing dot `．`
/// (U+FF0E), and a device name (`CON`, `nul.txt`, `COM1`, …) gets `_` after
/// the device part (`CON_`, `nul_.txt`). Unchanged (borrowed) when Windows
/// takes the name as it is.
pub fn windows_component(name: &str) -> Cow<'_, str> {
    let forbidden =
        |ch: char| WINDOWS_FORBIDDEN_CHARS.contains(ch) || ('\u{1}'..'\u{20}').contains(&ch);
    let stem_end = name.find('.').unwrap_or(name.len());
    let stem = name[..stem_end].trim_end_matches(' ');
    let reserved = WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem));
    if !reserved && !name.contains(forbidden) && !name.ends_with(['.', ' ']) {
        return Cow::Borrowed(name);
    }
    let mut out = String::with_capacity(name.len() + 8);
    let count = name.chars().count();
    for (index, ch) in name.chars().enumerate() {
        let last = index + 1 == count;
        let mapped = match ch {
            '<' => '\u{FF1C}',
            '>' => '\u{FF1E}',
            ':' => '\u{FF1A}',
            '"' => '\u{FF02}',
            '/' => '\u{FF0F}',
            '\\' => '\u{FF3C}',
            '|' => '\u{FF5C}',
            '?' => '\u{FF1F}',
            '*' => '\u{FF0A}',
            ch @ '\u{1}'..='\u{1F}' => char::from_u32(0x2400 + u32::from(ch)).unwrap_or('_'),
            ' ' if last => '\u{2420}',
            '.' if last => '\u{FF0E}',
            ch => ch,
        };
        out.push(mapped);
        if reserved && out.len() == stem.len() {
            out.push('_');
        }
    }
    Cow::Owned(out)
}

/// What is at a path of the tree [`MemberNames`] places members in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placed {
    Absent,
    Dir,
    /// A file, link or special file: anything but a folder.
    File,
}

/// The tree members are placed in: the index being built, or the paths an
/// Unpack has seen ([`MemberNames::place_tracked`]).
pub trait PlacedTree {
    fn placed(&self, path: &Path) -> Placed;
}

impl<S: std::hash::BuildHasher> PlacedTree for HashMap<PathBuf, bool, S> {
    fn placed(&self, path: &Path) -> Placed {
        match self.get(path) {
            None => Placed::Absent,
            Some(true) => Placed::Dir,
            Some(false) => Placed::File,
        }
    }
}

/// Where a member goes ([`MemberNames::place`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Relative, every component [`Component::Normal`]; empty only for a
    /// folder that is the root.
    pub path: PathBuf,
    /// Shown under another name than it is stored with (see
    /// [`Normalized::changed`], or a suffix against a collision).
    pub changed: bool,
    /// Replaces the file placed at `path` before (a TAR member stored again
    /// under the same name).
    pub replaces: bool,
}

/// Places the members of one archive, in archive order, at safe paths
/// ([`normalize`]) that do not collide. The index and Unpack each use one, so
/// they agree on every name.
pub struct MemberNames {
    windows: bool,
    replace_same: bool,
    outside: String,
    /// Folders that went to another name because a file had theirs: the
    /// normalised path, the path given instead.
    renamed_dirs: HashMap<PathBuf, PathBuf>,
    /// The paths given instead in [`Self::renamed_dirs`] (its values), so a
    /// free name is found without scanning them.
    renamed_dir_targets: HashSet<PathBuf>,
    /// Files given a suffix, by their stored name (for hard links).
    renamed_files: HashMap<Box<[u8]>, PathBuf>,
    /// Files whose names were changed ([`Normalized::changed`]): never
    /// replaced by a later member.
    changed_files: HashSet<PathBuf>,
    /// The next suffix to try for a path (so many equal names stay linear).
    next_suffix: HashMap<PathBuf, u64>,
    /// The tree of [`Self::place_tracked`].
    tracked: HashMap<PathBuf, bool>,
}

impl MemberNames {
    /// For this system (`windows` on Windows), every collision renamed.
    pub fn new(windows: bool) -> Self {
        Self {
            windows,
            replace_same: false,
            outside: outside_folder_name(),
            renamed_dirs: HashMap::new(),
            renamed_dir_targets: HashSet::new(),
            renamed_files: HashMap::new(),
            changed_files: HashSet::new(),
            next_suffix: HashMap::new(),
            tracked: HashMap::new(),
        }
    }

    /// For this system.
    pub fn native() -> Self {
        Self::new(cfg!(windows))
    }

    /// A file stored again under the name of an earlier file replaces it
    /// (TAR, where the last copy is the one `tar` extracts). The name is the
    /// same when it is the same path but for dropped `.` and empty
    /// components; names that had to change never replace or are replaced.
    #[must_use]
    pub fn replacing(mut self) -> Self {
        self.replace_same = true;
        self
    }

    /// Where the member stored as `raw` (a folder when `is_dir`) goes in
    /// `tree`, which the caller then adds it to (with its parent folders).
    pub fn place(
        &mut self,
        raw: &[u8],
        is_dir: bool,
        tree: &dyn PlacedTree,
    ) -> Result<Placement, NameRefusal> {
        let normalized = normalize_with(raw, self.windows, &self.outside)?;
        let mut changed = normalized.changed;
        let names: Vec<&OsStr> = normalized
            .path
            .components()
            .map(Component::as_os_str)
            .collect();
        if names.is_empty() && !is_dir {
            return Err(NameRefusal::Empty);
        }
        let mut path = PathBuf::new();
        let mut replaces = false;
        for (index, name) in names.iter().enumerate() {
            let candidate = path.join(name);
            if index + 1 < names.len() || is_dir {
                let target = self
                    .renamed_dirs
                    .get(&candidate)
                    .cloned()
                    .unwrap_or_else(|| candidate.clone());
                if target != candidate {
                    changed = true;
                }
                path = match tree.placed(&target) {
                    Placed::Absent | Placed::Dir => target,
                    Placed::File => {
                        let free = self.free_name(&candidate, true, tree);
                        self.renamed_dir_targets.insert(free.clone());
                        self.renamed_dirs.insert(candidate, free.clone());
                        changed = true;
                        free
                    }
                };
            } else {
                path = match tree.placed(&candidate) {
                    Placed::Absent => candidate,
                    Placed::File
                        if self.replace_same
                            && !normalized.changed
                            && !self.changed_files.contains(&candidate) =>
                    {
                        replaces = true;
                        candidate
                    }
                    Placed::File | Placed::Dir => {
                        let free = self.free_name(&candidate, false, tree);
                        self.renamed_files.insert(raw.into(), free.clone());
                        changed = true;
                        free
                    }
                };
                if changed && self.replace_same {
                    self.changed_files.insert(path.clone());
                }
            }
        }
        Ok(Placement {
            path,
            changed,
            replaces,
        })
    }

    /// [`Self::place`] in a tree of its own, which it records the member and
    /// its parent folders in (for Unpack, which keeps no index).
    pub fn place_tracked(&mut self, raw: &[u8], is_dir: bool) -> Result<Placement, NameRefusal> {
        let tracked = std::mem::take(&mut self.tracked);
        let placement = self.place(raw, is_dir, &tracked);
        self.tracked = tracked;
        let placement = placement?;
        for ancestor in placement.path.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            self.tracked.insert(ancestor.to_path_buf(), true);
        }
        if !placement.path.as_os_str().is_empty() {
            self.tracked.insert(placement.path.clone(), is_dir);
        }
        Ok(placement)
    }

    /// The path of the member stored as `raw` placed before (the file a TAR
    /// hard link names), if it can be told: renamed files by their stored
    /// name, others by their normalised name in the folders they went to.
    pub fn lookup(&self, raw: &[u8]) -> Option<PathBuf> {
        if let Some(path) = self.renamed_files.get(raw) {
            return Some(path.clone());
        }
        let normalized = normalize_with(raw, self.windows, &self.outside).ok()?;
        let mut path = PathBuf::new();
        let names: Vec<_> = normalized.path.components().collect();
        for (index, name) in names.iter().enumerate() {
            let candidate = path.join(name);
            path = if index + 1 < names.len() {
                self.renamed_dirs
                    .get(&candidate)
                    .cloned()
                    .unwrap_or(candidate)
            } else {
                candidate
            };
        }
        (!path.as_os_str().is_empty()).then_some(path)
    }

    /// A name next to `path` that `tree` does not hold: ` (n)` added to the
    /// name (before the extension of a file), from n = 2.
    fn free_name(&mut self, path: &Path, is_dir: bool, tree: &dyn PlacedTree) -> PathBuf {
        let name = path.file_name().unwrap_or_default();
        let (stem, extension) = if is_dir {
            (name, None)
        } else {
            match (path.file_stem(), path.extension()) {
                (Some(stem), Some(extension)) => (stem, Some(extension)),
                _ => (name, None),
            }
        };
        let next = self.next_suffix.entry(path.to_path_buf()).or_insert(2);
        loop {
            let mut candidate = stem.to_os_string();
            candidate.push(format!(" ({next})"));
            if let Some(extension) = extension {
                candidate.push(".");
                candidate.push(extension);
            }
            *next += 1;
            let candidate = path.with_file_name(candidate);
            if tree.placed(&candidate) == Placed::Absent
                && !self.renamed_dir_targets.contains(&candidate)
            {
                return candidate;
            }
        }
    }
}

/// A member shown under another name than the one stored in the archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenamedMember {
    /// The stored name ([`display_raw`]).
    pub stored: String,
    /// Where the member is shown.
    pub shown: PathBuf,
}

/// A member that is not shown, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedMember {
    /// The stored name ([`display_raw`], at most 200 characters).
    pub stored: String,
    pub reason: NameRefusal,
}

/// Which names of an archive were changed to be safe and which members were
/// skipped because their names cannot be shown (the first
/// [`MAX_REPORTED_NAMES`] of each by name, all counted).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameReport {
    pub renamed: Vec<RenamedMember>,
    pub renamed_count: usize,
    pub skipped: Vec<SkippedMember>,
    pub skipped_count: usize,
}

impl NameReport {
    /// Nothing to tell: every name is shown as stored.
    pub fn is_empty(&self) -> bool {
        self.renamed_count == 0 && self.skipped_count == 0
    }

    /// Records that the member stored as `raw` is shown at `shown`.
    pub fn renamed(&mut self, raw: &[u8], shown: &Path) {
        self.renamed_count += 1;
        if self.renamed.len() < MAX_REPORTED_NAMES {
            self.renamed.push(RenamedMember {
                stored: display_raw(raw),
                shown: shown.to_path_buf(),
            });
        }
    }

    /// Records that the member stored as `raw` is skipped for `reason`.
    pub fn skipped(&mut self, raw: &[u8], reason: NameRefusal) {
        self.skipped_count += 1;
        if self.skipped.len() < MAX_REPORTED_NAMES {
            let mut stored = display_raw(&raw[..raw.len().min(800)]);
            if stored.chars().count() > 200 {
                stored = stored.chars().take(200).collect::<String>() + "…";
            }
            self.skipped.push(SkippedMember { stored, reason });
        }
    }
}

#[cfg(test)]
#[path = "member_names_tests.rs"]
mod tests;
