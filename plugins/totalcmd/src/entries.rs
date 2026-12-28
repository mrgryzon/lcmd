//! What a file system plugin (WFX) lists, checked, as entries of lcmd; the names of files,
//! which the plugin writes with `\`; and a short memory of folders.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use lcmd_plugin::filesystem::Entry;
use lcmd_plugin::{ErrorCode, ErrorReply};

use crate::native::wfx::{FOLDER, Found, Info};

/// `FILE_ATTRIBUTE_VOLUME` and `FILE_ATTRIBUTE_REPARSE_POINT`.
const VOLUME: u32 = 0x8;
const REPARSE_POINT: u32 = 0x400;
/// The mode of Unix is in a field of its own (Double Commander).
const UNIX_MODE: u32 = 0x8000_0000;
/// Read-only, hidden, system, archive.
const SHOWN: u32 = 0x27;
/// The type of a file in a mode, and that of a symbolic link.
const TYPE: u32 = 0o170_000;
const LINK: u32 = 0o120_000;

/// Stands for characters of a name lcmd or the plugin's own paths cannot have. A name with it
/// can be seen, but not given back to the plugin.
const REPLACED: char = '\u{fffd}';

/// How long a folder is remembered. lcmd asks about each file before it reads it, and the
/// interface can only list whole folders.
const MEMORY: Duration = Duration::from_secs(5);
/// How many folders, and how many entries of all of them.
const MAX_FOLDERS: usize = 8;
const MAX_ENTRIES: usize = 200_000;

/// An entry and what the plugin wants to be told about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    pub entry: Entry,
    pub info: Info,
    /// Not from the plugin: this program has just made the file.
    pub is_guess: bool,
}

impl Known {
    pub fn guess(entry: Entry, info: Info) -> Self {
        Self {
            entry,
            info,
            is_guess: true,
        }
    }
}

/// A `FILETIME` as seconds since 1970; `None` for none: 0, or the values that mean that
/// (0xFFFFFFFF and 0xFFFFFFFE), and what no clock says.
fn seconds(time: u64) -> Option<f64> {
    const STEPS: u64 = 10_000_000;
    if time == 0 || time > i64::MAX.unsigned_abs() {
        return None;
    }
    #[allow(clippy::cast_precision_loss)] // less than a microsecond
    let fraction = (time % STEPS) as f64 / STEPS as f64;
    let whole = u32::try_from((time / STEPS).checked_sub(EPOCH)?).ok()?;
    Some(f64::from(whole) + fraction)
}

/// 1970 in seconds since 1601.
const EPOCH: u64 = 11_644_473_600;

/// Seconds since 1970 as a `FILETIME`.
pub fn file_time(seconds: f64) -> Option<u64> {
    #[allow(clippy::cast_precision_loss)]
    let since_1601 = seconds + EPOCH as f64;
    // Up to the year 9999.
    if !(1.0..265_000_000_000.0).contains(&since_1601) {
        return None;
    }
    // Whole seconds on their own, as the sum has too many digits for the type.
    let (whole, fraction) = (since_1601.floor(), seconds - seconds.floor());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // checked above
    let time = (whole as u64) * 10_000_000 + (fraction * 1e7) as u64;
    Some(time)
}

/// The size, if the plugin knows it: some say -1 or -2.
fn size(size: u64) -> Option<u64> {
    (size <= i64::MAX.unsigned_abs() && size != 0xffff_ffff_0000_0000).then_some(size)
}

/// The entry for what the plugin has listed; `None` for what is none. `in_root`: the folder
/// is the root, where plugins list connections.
pub fn entry(found: &Found, in_root: bool) -> Option<Known> {
    if matches!(found.name.as_str(), "" | "." | "..") {
        return None;
    }
    let mut name: String = found
        .name
        .chars()
        .map(|c| match c {
            '/' | '\\' => REPLACED,
            c if c.is_control() => REPLACED,
            c => c,
        })
        .collect();
    if found.is_damaged && !name.contains(REPLACED) {
        name.push(REPLACED);
    }
    let has = |flag| found.attributes & flag != 0;
    let mode = has(UNIX_MODE).then_some(found.mode);
    let is_link = has(REPARSE_POINT) || mode.is_some_and(|mode| mode & TYPE == LINK);
    // Some plugins mark connections as volumes or links and not as folders. One with a mode is
    // a link without any permissions, which links on a server have.
    let is_connection = in_root
        && match mode {
            None => has(VOLUME) || has(REPARSE_POINT),
            Some(mode) => mode == LINK,
        };
    let mode = mode.filter(|_| !is_connection);
    let folder = has(FOLDER) || is_connection;
    // That of a link is the length of its path, and the plugin reads the file it leads to.
    let size = size(found.size).filter(|_| !folder && !is_link);
    let entry = Entry {
        name,
        folder,
        size,
        // Many plugins say 0 when they do not know.
        estimated: size == Some(0),
        modified: seconds(found.modified),
        created: seconds(found.created),
        mode: mode.map(|mode| mode & 0o7777),
        attributes: mode.is_none().then_some(found.attributes & SHOWN),
        // Deleting it must not delete what it leads to. Where that is, no plugin says.
        link: (folder && (is_link || is_connection)).then(String::new),
        broken: false,
    };
    let info = Info {
        size: found.size,
        modified: found.modified,
        attributes: found.attributes,
    };
    Some(Known {
        entry,
        info,
        is_guess: false,
    })
}

/// Makes sure that the folder has the name only once: lcmd leaves out a second one, and
/// nobody would see that there was another. The same name again is dropped, and `false`.
pub fn is_new(names: &mut HashSet<String>, name: &mut String) -> bool {
    if names.insert(name.clone()) {
        return true;
    }
    if !name.contains(REPLACED) {
        return false;
    }
    for number in 2..1000 {
        let other = format!("{name} ({number})");
        if names.insert(other.clone()) {
            *name = other;
            return true;
        }
    }
    false
}

/// The path of lcmd as the plugin writes it.
pub fn to_plugin(path: &str) -> Result<String, ErrorReply> {
    let wrong = |text: &str| Err(ErrorReply::new(ErrorCode::Io, text));
    if path == "/" {
        return Ok("\\".into());
    }
    let mut own = String::with_capacity(path.len());
    let Some(names) = path.strip_prefix('/') else {
        return wrong("This is no path.");
    };
    for name in names.split('/') {
        if name.contains(REPLACED) {
            return wrong(
                "The name has characters that cannot be shown or passed on, so nothing can be \
                 done with this file here.",
            );
        }
        if name.contains(|c: char| c == '\\' || c.is_control()) {
            return wrong("A name on this system cannot have \\ or control characters.");
        }
        if matches!(name, "" | "." | "..") {
            return wrong("This is no path.");
        }
        own.push('\\');
        own.push_str(name);
    }
    Ok(own)
}

/// The folder a path is in, and its name there.
pub fn split(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some((folder, name)) => (folder, name),
        None => ("/", path),
    }
}

/// What is known of a name.
#[derive(Clone, Debug, PartialEq)]
pub enum Memorised {
    There(Known),
    Missing,
    /// The folder has to be listed.
    Unknown,
}

/// Folders that were listed a moment ago, by the path lcmd has for them. Changes that go
/// through this program are made here as well, or each new file would mean another listing.
#[derive(Default)]
pub struct Memory {
    /// The oldest first.
    folders: VecDeque<(String, Instant, HashMap<String, Known>)>,
}

impl Memory {
    /// What the folder of `path` has under its name.
    pub fn find(&self, path: &str) -> Memorised {
        let (folder, name) = split(path);
        let found = self.folders.iter().find(|(path, ..)| path == folder);
        let Some((_, _, entries)) = found.filter(|(_, since, _)| since.elapsed() < MEMORY) else {
            return Memorised::Unknown;
        };
        match entries.get(name) {
            Some(known) => Memorised::There(known.clone()),
            None => Memorised::Missing,
        }
    }

    pub fn put(&mut self, folder: &str, entries: HashMap<String, Known>) {
        self.forget(folder);
        self.folders
            .push_back((folder.to_owned(), Instant::now(), entries));
        let count = |memory: &Self| -> usize {
            memory
                .folders
                .iter()
                .map(|(.., entries)| entries.len())
                .sum()
        };
        while self.folders.len() > MAX_FOLDERS || count(self) > MAX_ENTRIES {
            self.folders.pop_front();
        }
    }

    pub fn forget(&mut self, folder: &str) {
        self.folders.retain(|(path, ..)| path != folder);
    }

    pub fn clear(&mut self) {
        self.folders.clear();
    }

    /// Changes what is known of `path`: `None` when it is gone, with all that was in it.
    pub fn set(&mut self, path: &str, known: Option<Known>) {
        let inside = format!("{path}/");
        self.folders
            .retain(|(folder, ..)| folder != path && !folder.starts_with(&inside));
        let (folder, name) = split(path);
        let found = self.folders.iter_mut().find(|(path, ..)| path == folder);
        if let Some((.., entries)) = found {
            match known {
                Some(mut known) => {
                    name.clone_into(&mut known.entry.name);
                    entries.insert(name.to_owned(), known);
                }
                None => {
                    entries.remove(name);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(name: &str, attributes: u32) -> Found {
        Found {
            name: name.into(),
            attributes,
            size: 5,
            ..Found::default()
        }
    }

    #[test]
    fn names_that_would_lead_elsewhere_are_changed() {
        for name in ["", ".", ".."] {
            assert_eq!(entry(&found(name, 0), false), None);
        }
        for name in ["a/b", "a\\b", "..\\x", "/etc", "a\nb", "a\u{7f}"] {
            let known = entry(&found(name, 0), false).unwrap();
            assert!(known.entry.name.contains(REPLACED), "{name:?}");
            assert!(!known.entry.name.contains(['/', '\\', '\n']));
            assert!(to_plugin(&format!("/{}", known.entry.name)).is_err());
        }
        let damaged = Found {
            is_damaged: true,
            ..found("abc", 0)
        };
        assert_eq!(entry(&damaged, false).unwrap().entry.name, "abc\u{fffd}");
        for name in ["...", "a b", "żółw", "a:b", "C:", "~", "con"] {
            assert_eq!(entry(&found(name, 0), false).unwrap().entry.name, name);
        }
    }

    #[test]
    fn each_name_is_there_once() {
        let mut names = HashSet::new();
        let mut add = |name: &str| {
            let mut name = name.to_owned();
            is_new(&mut names, &mut name).then_some(name)
        };
        assert_eq!(add("a").as_deref(), Some("a"));
        assert_eq!(add("a"), None);
        assert_eq!(add("\u{fffd}").as_deref(), Some("\u{fffd}"));
        assert_eq!(add("\u{fffd}").as_deref(), Some("\u{fffd} (2)"));
        assert_eq!(add("\u{fffd}").as_deref(), Some("\u{fffd} (3)"));
    }

    #[test]
    fn sizes_and_times_that_mean_unknown_are_left_out() {
        let of = |size, modified| {
            let found = Found {
                size,
                modified,
                ..found("a", 0)
            };
            entry(&found, false).unwrap().entry
        };
        let day = (EPOCH + 86_400) * 10_000_000 + 5_000_000;
        assert_eq!(of(7, day).size, Some(7));
        assert_eq!(of(7, day).modified, Some(86_400.5));
        assert!(!of(7, 0).estimated && of(0, 0).estimated);
        let large = 5 << 32 | 1;
        assert_eq!(of(large, 0).size, Some(large));
        for size in [u64::MAX, u64::MAX - 1, 1 << 63, 0xffff_ffff << 32] {
            assert_eq!(of(size, 0).size, None, "{size:x}");
        }
        for time in [
            0,
            0xffff_ffff_ffff_fffe,
            u64::MAX,
            1 << 63,
            1,
            i64::MAX as u64,
        ] {
            assert_eq!(of(1, time).modified, None, "{time:x}");
        }
    }

    #[test]
    fn times_go_there_and_back() {
        for time in [0.0, 1_766_570_400.5, 86_400.25] {
            let there = file_time(time).unwrap();
            assert_eq!(there % 10, 0);
            assert_eq!(seconds(there), Some(time));
        }
        for wrong in [f64::NAN, f64::INFINITY, -1e300, 1e300, -11_644_473_600.0] {
            assert_eq!(file_time(wrong), None, "{wrong}");
        }
        assert_eq!(file_time(-0.5), Some(EPOCH * 10_000_000 - 5_000_000));
    }

    #[test]
    fn a_link_to_a_folder_is_no_folder() {
        let of = |attributes, mode, in_root| {
            let found = Found {
                mode,
                ..found("a", attributes)
            };
            let entry = entry(&found, in_root).unwrap().entry;
            (entry.folder, entry.link.is_some())
        };
        assert_eq!(of(0x10, 0, false), (true, false));
        assert_eq!(of(0x410, 0, false), (true, true));
        assert_eq!(of(UNIX_MODE | 0x10, 0o120_777, false), (true, true));
        assert_eq!(of(UNIX_MODE | 0x10, 0o040_755, false), (true, false));
        assert_eq!(of(UNIX_MODE, 0o100_644, true), (false, false));
        // Reading it reads what it leads to.
        assert_eq!(of(0x400, 0, false), (false, false));
        // Connections.
        assert_eq!(of(0x400, 0, true), (true, true));
        assert_eq!(of(0x8, 0, true), (true, true));
        assert_eq!(of(0x10, 0, true), (true, false));
        assert_eq!(of(0x20, 0, true), (false, false));
        let mode = Found {
            mode: 0o100_4755,
            ..found("a", UNIX_MODE | 0x20)
        };
        let known = entry(&mode, false).unwrap().entry;
        assert_eq!((known.mode, known.attributes), (Some(0o4755), None));
    }

    #[test]
    fn paths_get_the_form_of_the_plugin() {
        assert_eq!(to_plugin("/").unwrap(), "\\");
        assert_eq!(to_plugin("/a b/żółw.x").unwrap(), "\\a b\\żółw.x");
        for path in [
            "", "a", "//", "/a/", "/../a", "/a/.", "/a\\b", "/a\0", "/a\nb",
        ] {
            assert!(to_plugin(path).is_err(), "{path:?}");
        }
        assert_eq!(split("/a"), ("/", "a"));
        assert_eq!(split("/a/b/c"), ("/a/b", "c"));
    }

    #[test]
    fn the_memory_follows_changes_and_is_limited() {
        let known = |name: &str| entry(&found(name, 0), false).unwrap();
        let entries = |names: &[&str]| -> HashMap<String, Known> {
            names
                .iter()
                .map(|name| ((*name).to_owned(), known(name)))
                .collect()
        };
        let mut memory = Memory::default();
        assert_eq!(memory.find("/a/b"), Memorised::Unknown);
        memory.put("/a", entries(&["b", "c"]));
        memory.put("/a/b", entries(&["d"]));
        memory.put("/a/bc", entries(&["e"]));
        assert_eq!(memory.find("/a/b/d"), Memorised::There(known("d")));
        assert_eq!(memory.find("/a/x"), Memorised::Missing);
        memory.set("/a/new", Some(known("old name")));
        assert_eq!(memory.find("/a/new"), Memorised::There(known("new")));
        memory.set("/a/b", None);
        assert_eq!(memory.find("/a/b"), Memorised::Missing);
        assert_eq!(memory.find("/a/b/d"), Memorised::Unknown);
        assert_eq!(memory.find("/a/bc/e"), Memorised::There(known("e")));
        for number in 0..20 {
            memory.put(&format!("/{number}"), entries(&["x"]));
        }
        assert_eq!(memory.folders.len(), MAX_FOLDERS);
        assert_eq!(memory.find("/19/x"), Memorised::There(known("x")));
        assert_eq!(memory.find("/a/bc/e"), Memorised::Unknown);
    }
}
