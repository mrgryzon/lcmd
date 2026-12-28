//! The names of the functions a program library offers, read from the file without loading
//! it: they tell which kind of plugin it is and what it can do. The file is untrusted; what
//! does not add up ends the search.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;

/// The largest file that is looked at.
const MAX_FILE: usize = 256 * 1024 * 1024;
/// The most names, and the longest one.
const MAX_NAMES: usize = 100_000;
const MAX_NAME: usize = 200;
/// The most sections of a file. Both formats have 16 bits for the number.
const MAX_SECTIONS: usize = 0xffff;

/// The functions of a library.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exports(BTreeSet<String>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Packer,
    FileSystem,
    Content,
}

impl Exports {
    /// Those of the file; `None` when they cannot be found, as in some compressed files.
    pub fn read(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        let file = File::open(path).ok()?;
        file.take(MAX_FILE as u64).read_to_end(&mut bytes).ok()?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let file = Bytes(bytes);
        let names = if bytes.starts_with(b"\x7fELF") {
            elf(file)?
        } else {
            pe(file)?
        };
        (!names.is_empty()).then_some(Self(names))
    }

    /// Whether there is this function, for either kind of characters.
    pub fn has(&self, name: &str) -> bool {
        self.0.contains(name) || self.0.contains(&format!("{name}W"))
    }

    /// The kinds of plugins it is.
    pub fn kinds(&self) -> Vec<Kind> {
        let all = |names: &[&str]| names.iter().all(|name| self.has(name));
        let mut kinds = Vec::new();
        if all(&["OpenArchive", "ProcessFile", "CloseArchive"]) {
            kinds.push(Kind::Packer);
        }
        if all(&["FsInit", "FsFindFirst", "FsFindNext", "FsFindClose"]) {
            kinds.push(Kind::FileSystem);
        }
        // File system plugins can have them, too, for the files in their places.
        if all(&["ContentGetSupportedField", "ContentGetValue"]) {
            kinds.push(Kind::Content);
        }
        kinds
    }

    /// What lcmd may offer with a file system plugin: the words of `can`.
    pub fn abilities(&self) -> Vec<&'static str> {
        let mut can = Vec::new();
        let has_rename = self.has("FsRenMovFile");
        let has_delete = self.has("FsDeleteFile");
        if self.has("FsPutFile") {
            can.push("write");
            if !has_rename {
                // A file that exists is not replaced then, so it is never lost.
                can.push("atomic_write");
            }
        }
        if self.has("FsMkDir") {
            can.push("create_folder");
        }
        if has_delete {
            can.push("remove");
            if self.has("FsRemoveDir") {
                can.push("remove_folder");
            }
        }
        if has_rename {
            can.extend(["rename", "move", "copy"]);
        }
        if self.has("FsSetTime") {
            can.push("set_modified");
        }
        can
    }
}

impl FromIterator<String> for Exports {
    fn from_iter<T: IntoIterator<Item = String>>(names: T) -> Self {
        Self(names.into_iter().collect())
    }
}

/// Numbers and texts at places a file names, which need not exist.
#[derive(Clone, Copy)]
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn array<const N: usize>(self, at: usize) -> Option<[u8; N]> {
        self.0.get(at..at.checked_add(N)?)?.try_into().ok()
    }

    fn u16(self, at: usize) -> Option<usize> {
        self.array(at).map(u16::from_le_bytes).map(usize::from)
    }

    fn u32(self, at: usize) -> Option<usize> {
        usize::try_from(u32::from_le_bytes(self.array(at)?)).ok()
    }

    fn u64(self, at: usize) -> Option<usize> {
        usize::try_from(u64::from_le_bytes(self.array(at)?)).ok()
    }

    /// The name of a function; `None` when it is none a plugin could have.
    fn name(self, at: usize) -> Option<String> {
        let rest = self.0.get(at..)?;
        let rest = &rest[..rest.len().min(MAX_NAME)];
        let end = rest.iter().position(|byte| *byte == 0)?;
        let name = std::str::from_utf8(&rest[..end]).ok()?;
        (!name.is_empty()).then(|| plain(name).to_owned())
    }
}

/// The name without what compilers for 32-bit Windows add: `_Name@8`.
fn plain(name: &str) -> &str {
    name.strip_prefix('_')
        .and_then(|name| name.split_once('@'))
        .filter(|(_, bytes)| bytes.parse::<u32>().is_ok())
        .map_or(name, |(name, _)| name)
}

/// The names in the export table of a library for Windows.
fn pe(file: Bytes<'_>) -> Option<BTreeSet<String>> {
    if !file.0.starts_with(b"MZ") {
        return None;
    }
    // Limited, so that the sums below fit in any number.
    let header = file.u32(60).filter(|at| *at < MAX_FILE)?;
    if file.array(header)? != *b"PE\0\0" {
        return None;
    }
    let sections = file.u16(header + 6)?;
    let optional = header + 24;
    let table = optional + file.u16(header + 20)?;
    // Where the list of tables begins, of which the exports are the first.
    let tables = match file.u16(optional)? {
        0x10b => optional + 96,
        0x20b => optional + 112,
        _ => return None,
    };
    // The place in the file of an address in memory.
    let place = |address: usize| {
        (0..sections).find_map(|number| {
            let section = table + 40 * number;
            let start = file.u32(section + 12)?;
            let (size, data) = (file.u32(section + 16)?, file.u32(section + 20)?);
            let offset = address.checked_sub(start)?;
            let place = (offset < size).then(|| data.checked_add(offset))?;
            place.filter(|place| *place < MAX_FILE)
        })
    };
    let exports = place(file.u32(tables)?)?;
    let count = file.u32(exports + 24)?;
    let list = place(file.u32(exports + 32)?)?;
    let names = (0..count.min(MAX_NAMES)).map_while(|number| file.u32(list + 4 * number));
    Some(names.filter_map(|name| file.name(place(name)?)).collect())
}

/// The names in the table for the dynamic linker of a library for Linux.
fn elf(file: Bytes<'_>) -> Option<BTreeSet<String>> {
    const DYNSYM: usize = 11;
    // The class: 32 or 64 bits; then the byte order, the first of two.
    let is_64 = match file.array(4)? {
        [1, 1] => false,
        [2, 1] => true,
        _ => return None,
    };
    // Limited for the same reason.
    let word = |at| {
        let word = if is_64 { file.u64(at) } else { file.u32(at) };
        word.filter(|word| *word < MAX_FILE)
    };
    let sections = word(if is_64 { 40 } else { 32 })?;
    let (size, count) = if is_64 {
        (file.u16(58)?, file.u16(60)?)
    } else {
        (file.u16(46)?, file.u16(48)?)
    };
    let section = |number: usize| sections.checked_add(number.checked_mul(size)?);
    // Where a section is in the file, and how long.
    let extent = |section: usize| {
        let at = section.checked_add(if is_64 { 24 } else { 16 })?;
        Some((word(at)?, word(at + if is_64 { 8 } else { 4 })?))
    };
    let symbols = (0..count.min(MAX_SECTIONS))
        .filter_map(section)
        .find(|section| section.checked_add(4).and_then(|at| file.u32(at)) == Some(DYNSYM))?;
    let texts = file.u32(symbols.checked_add(if is_64 { 40 } else { 24 })?)?;
    let (texts, _) = extent(section(texts)?)?;
    let (start, length) = extent(symbols)?;
    let (size, defined) = if is_64 { (24, 6) } else { (16, 14) };
    let mut names = BTreeSet::new();
    for number in 0..(length / size).min(MAX_NAMES) {
        let symbol = start.checked_add(number * size)?;
        // One without a section is wanted from another library.
        if file.u16(symbol.checked_add(defined)?)? != 0 {
            let name = texts.checked_add(file.u32(symbol)?)?;
            names.extend(file.name(name));
        }
    }
    Some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> Exports {
        Exports(names.iter().map(|name| (*name).to_owned()).collect())
    }

    /// A library for Windows with these functions.
    fn library(names: &[&str], is_64: bool) -> Vec<u8> {
        let mut file = vec![0; 0x400];
        let mut put = |at: usize, bytes: &[u8]| {
            if file.len() < at + bytes.len() {
                file.resize(at + bytes.len(), 0);
            }
            file[at..at + bytes.len()].copy_from_slice(bytes);
        };
        let number = |number: usize| u32::try_from(number).unwrap().to_le_bytes();
        put(0, b"MZ");
        put(60, &number(0x80));
        put(0x80, b"PE\0\0");
        put(0x86, &[1, 0]);
        put(0x94, &[0xf0, 0]);
        put(0x98, if is_64 { &[0x0b, 2] } else { &[0x0b, 1] });
        put(0x98 + if is_64 { 112 } else { 96 }, &number(0x1000));
        // The section at the address 0x1000 is at 0x400 in the file.
        let section = 0x98 + 0xf0;
        put(section + 12, &number(0x1000));
        put(section + 16, &number(0x10000));
        put(section + 20, &number(0x400));
        put(0x400 + 24, &number(names.len()));
        put(0x400 + 32, &number(0x1000 + 40));
        let mut text = 40 + 4 * names.len();
        for (index, name) in names.iter().enumerate() {
            put(0x400 + 40 + 4 * index, &number(0x1000 + text));
            put(0x400 + text, name.as_bytes());
            put(0x400 + text + name.len(), &[0]);
            text += name.len() + 1;
        }
        file
    }

    #[test]
    fn names_are_found_in_libraries_for_windows() {
        for is_64 in [true, false] {
            let file = library(&["FsInit", "_FsFindFirst@8", "_x", "@y@4"], is_64);
            let found = Exports::parse(&file).unwrap();
            assert_eq!(found, set(&["FsInit", "FsFindFirst", "_x", "@y@4"]));
        }
        assert_eq!(Exports::parse(&library(&[], true)), None);
    }

    #[test]
    fn names_are_found_in_libraries_for_linux() {
        // This program exports nothing; a plugin of the tests does (`tests/install.rs`).
        let _ = Exports::read(&std::env::current_exe().unwrap());
        let mut file = vec![0; 0x200];
        file[..6].copy_from_slice(b"\x7fELF\x02\x01");
        file[40] = 0x40;
        file[58] = 64;
        file[60] = 2;
        // The symbols, and their texts in the section with the number 1.
        file[0x44] = 11;
        file[0x40 + 24..][..2].copy_from_slice(&[0, 1]);
        file[0x40 + 32] = 48;
        file[0x40 + 40] = 1;
        file[0x80 + 24..][..2].copy_from_slice(&[0x80, 1]);
        file[0x100] = 1;
        file[0x106] = 5;
        // The second one belongs to another library.
        file[0x118] = 8;
        file[0x180..][..13].copy_from_slice(b"\0FsInit\0other");
        assert_eq!(Exports::parse(&file), Some(set(&["FsInit"])));
    }

    #[test]
    fn damaged_files_end_the_search() {
        let good = library(&["FsInit", "FsFindFirst"], true);
        for cut in 0..good.len() {
            let _ = Exports::parse(&good[..cut]);
        }
        for at in (0..0x200).chain(0x400..good.len()) {
            for value in [0, 1, 0x7f, 0xff] {
                let mut file = good.clone();
                file[at..(at + 4).min(good.len())].fill(value);
                let _ = Exports::parse(&file);
            }
        }
        let mut elf = b"\x7fELF\x02\x01".to_vec();
        elf.resize(200, 0xff);
        assert_eq!(Exports::parse(&elf), None);
        assert_eq!(Exports::parse(b""), None);
        assert_eq!(Exports::parse(b"text"), None);
    }

    #[test]
    fn functions_tell_the_kind_and_the_abilities() {
        let packer = ["OpenArchiveW", "ProcessFile", "CloseArchive"];
        let files = ["FsInitW", "FsFindFirst", "FsFindNextW", "FsFindClose"];
        assert_eq!(set(&packer).kinds(), [Kind::Packer]);
        assert_eq!(set(&files).kinds(), [Kind::FileSystem]);
        assert_eq!(set(&[&packer[..], &files].concat()).kinds().len(), 2);
        let content = ["ContentGetSupportedField", "ContentGetValueW"];
        assert_eq!(set(&content).kinds(), [Kind::Content]);
        assert_eq!(
            set(&[&files[..], &content].concat()).kinds(),
            [Kind::FileSystem, Kind::Content]
        );
        assert_eq!(set(&["FsInit", "ContentGetValue"]).kinds(), []);
        let can = |names: &[&str]| set(names).abilities();
        assert_eq!(can(&files), [""; 0]);
        assert_eq!(can(&["FsPutFileW"]), ["write", "atomic_write"]);
        assert_eq!(
            can(&["FsPutFile", "FsRenMovFile"]),
            ["write", "rename", "move", "copy"]
        );
        // Without the other, this one would be refused by lcmd.
        assert_eq!(can(&["FsRemoveDir"]), [""; 0]);
        assert_eq!(
            can(&["FsRemoveDir", "FsDeleteFileW", "FsMkDirW", "FsSetTime"]),
            ["create_folder", "remove", "remove_folder", "set_modified"]
        );
    }
}
