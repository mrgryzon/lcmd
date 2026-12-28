use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use proptest::prelude::*;

use super::descript::{DescriptIon, FILE_NAME, MAX_FILE_BYTES, normalize};
#[cfg(target_os = "linux")]
use super::xattr;
use super::{
    CommentBatch, CommentChange, CommentError, CommentMove, CommentSync, DescriptStore,
    FolderComments, one_line, transfer,
};
use crate::code_page::CodePage;
use crate::config::CommentStorage;
use crate::vfs::{CancelToken, FsInfo, ReadSeek, VfsCaps, WriteOpts};
use crate::{Entry, LocalVfs, Location, Vfs, VfsError, VfsRegistry};

const CP: CodePage = CodePage::Cp1250;

fn parse(bytes: &[u8]) -> DescriptIon {
    DescriptIon::parse(bytes, CP)
}

fn comments_of(bytes: &[u8]) -> Vec<(String, String)> {
    parse(bytes)
        .comments()
        .into_iter()
        .map(|(name, comment)| (name.to_owned(), comment.to_owned()))
        .collect()
}

fn pair(name: &str, comment: &str) -> (String, String) {
    (name.to_owned(), comment.to_owned())
}

// ---- the format ----------------------------------------------------------

#[test]
fn reads_names_comments_and_quoted_names_with_either_line_end() {
    let text = b"plain.txt First file\r\n\"my file.txt\" Has a space\nTAB.txt\tTab separated\r\n";
    assert_eq!(
        comments_of(text),
        vec![
            pair("plain.txt", "First file"),
            pair("my file.txt", "Has a space"),
            pair("TAB.txt", "Tab separated"),
        ]
    );
}

#[test]
fn a_byte_order_mark_means_utf8_and_is_not_part_of_the_first_name() {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice("żółw.txt Zażółć gęślą jaźń\r\n".as_bytes());
    assert_eq!(
        comments_of(&bytes),
        vec![pair("żółw.txt", "Zażółć gęślą jaźń")]
    );
}

#[test]
fn utf8_without_a_mark_is_utf8_and_other_bytes_use_the_legacy_page() {
    assert_eq!(
        comments_of("a.txt Zażółć\r\n".as_bytes()),
        vec![pair("a.txt", "Zażółć")]
    );
    // Windows-1250: "Zażółć" is Za\xbf\xf3\xb3\xe6, not valid UTF-8.
    assert_eq!(
        comments_of(b"a.txt Za\xbf\xf3\xb3\xe6\r\n"),
        vec![pair("a.txt", "Zażółć")]
    );
    assert_eq!(
        DescriptIon::parse(b"a.txt \xcf\xf0\xe8\xe2\xe5\xf2\r\n", CodePage::Cp1251).get("a.txt"),
        Some("Привет")
    );
}

#[test]
fn a_multi_line_comment_ends_with_the_mark_and_unescapes() {
    let mut bytes = b"a.txt first\\nsecond \\\\ end".to_vec();
    bytes.extend_from_slice(&[0x04, 0xC2]);
    bytes.extend_from_slice(b"\r\nb.txt one\\ntwo\r\n");
    let comments = comments_of(&bytes);
    assert_eq!(comments[0], pair("a.txt", "first\nsecond \\ end"));
    // Without the mark the backslash is literal.
    assert_eq!(comments[1], pair("b.txt", "one\\ntwo"));
}

#[test]
fn a_multi_line_comment_in_a_legacy_file_is_decoded_too() {
    let mut bytes = b"a.txt Za\xbf\xf3\\n\xb3\xe6".to_vec();
    bytes.extend_from_slice(&[0x04, 0xC2]);
    bytes.extend_from_slice(b"\r\n");
    assert_eq!(comments_of(&bytes), vec![pair("a.txt", "Zażó\nłć")]);
}

#[test]
fn names_match_exactly_first_then_in_other_case() {
    let document = parse(b"Readme.TXT upper\r\nreadme.txt lower\r\nOnly.Upper x\r\n");
    assert_eq!(document.get("readme.txt"), Some("lower"));
    assert_eq!(document.get("Readme.TXT"), Some("upper"));
    assert_eq!(document.get("README.txt"), Some("upper"));
    assert_eq!(document.get("only.upper"), Some("x"));
    assert_eq!(document.get("missing"), None);
    let table = document.to_folder_comments();
    assert_eq!(table.get("readme.txt"), Some("lower"));
    assert_eq!(table.get("ONLY.UPPER"), Some("x"));
    assert_eq!(table.get_os(OsStr::new("Only.Upper")), Some("x"));
}

#[test]
fn writing_uses_a_mark_crlf_quotes_and_escapes() {
    let mut document = DescriptIon::default();
    document.set("plain.txt", Some("one line")).unwrap();
    document.set("my file.txt", Some("two\nlines \\")).unwrap();
    let mut expected = vec![0xEF, 0xBB, 0xBF];
    expected.extend_from_slice(b"plain.txt one line\r\n\"my file.txt\" two\\nlines \\\\");
    expected.extend_from_slice(&[0x04, 0xC2]);
    expected.extend_from_slice(b"\r\n");
    assert_eq!(document.to_bytes(), expected);
    // And reads back.
    assert_eq!(
        parse(&document.to_bytes()).comments(),
        vec![("plain.txt", "one line"), ("my file.txt", "two\nlines \\")]
    );
}

#[test]
fn changing_an_entry_keeps_unknown_lines_and_the_order() {
    let original = b"; comment of another program\r\nfirst.txt one\r\n\r\nGHOST.TXT for a missing file\r\n\"bad quote and text\r\nlast.txt end\r\n";
    let mut document = parse(original);
    document.set("first.txt", Some("changed")).unwrap();
    document.set("new.txt", Some("added")).unwrap();
    document.set("LAST.txt", None).unwrap();
    let text = String::from_utf8(document.to_bytes()).unwrap();
    assert_eq!(
        text.trim_start_matches('\u{FEFF}'),
        "; comment of another program\r\nfirst.txt changed\r\n\r\nGHOST.TXT for a missing file\r\n\"bad quote and text\r\nnew.txt added\r\n"
    );
}

#[test]
fn setting_a_name_in_other_case_changes_the_existing_entry() {
    let mut document = parse(b"Photo.JPG old\r\n");
    document.set("photo.jpg", Some("new")).unwrap();
    assert_eq!(document.comments(), vec![("Photo.JPG", "new")]);
}

#[test]
fn a_file_with_nothing_left_is_empty() {
    let mut document = parse(b"a.txt one\r\n\r\n");
    assert!(!document.is_empty());
    document.set("a.txt", None).unwrap();
    assert!(document.is_empty());
    assert!(!parse(b"; foreign\r\n").is_empty());
    assert!(DescriptIon::default().is_empty());
}

#[test]
fn names_the_format_cannot_hold_are_refused() {
    let mut document = DescriptIon::default();
    for name in ["", "say \"hi\".txt", "line\nbreak", " leading"] {
        assert!(document.set(name, Some("x")).is_err(), "{name:?}");
    }
    assert!(document.is_empty());
}

#[test]
fn comments_are_normalized() {
    assert_eq!(normalize("  a\r\nb\rc\td\u{4}e  "), "a\nb\nc de");
    assert_eq!(normalize("\n\n"), "");
    assert_eq!(normalize(&"x".repeat(100_000)).chars().count(), 32 * 1024);
    assert_eq!(one_line("a\nb \n c"), "a ⏎ b ⏎ c");
    assert_eq!(one_line("single"), "single");
}

proptest! {
    #[test]
    fn garbage_never_panics_and_always_parses(bytes in proptest::collection::vec(any::<u8>(), 0..400)) {
        let document = parse(&bytes);
        let written = document.to_bytes();
        // What was read can be written and read again to the same entries.
        let reparsed = parse(&written);
        prop_assert_eq!(reparsed.comments(), document.comments());
        let _ = document.to_folder_comments();
    }

    #[test]
    fn garbage_with_marks_and_quotes_never_panics(
        parts in proptest::collection::vec(
            prop_oneof![
                Just(b"\"".to_vec()),
                Just(b" ".to_vec()),
                Just(b"\r\n".to_vec()),
                Just(vec![0x04, 0xC2]),
                Just(b"\\".to_vec()),
                Just(b"\\n".to_vec()),
                Just(vec![0xEF, 0xBB, 0xBF]),
                "[a-z]{1,4}".prop_map(String::into_bytes),
                proptest::collection::vec(any::<u8>(), 1..4),
            ],
            0..40,
        )
    ) {
        let bytes: Vec<u8> = parts.concat();
        let document = parse(&bytes);
        let again = parse(&document.to_bytes());
        prop_assert_eq!(again.comments(), document.comments());
    }

    #[test]
    fn write_then_read_gives_the_same_comments(
        entries in proptest::collection::btree_map(
            "[a-zA-Z0-9 ._żółć-]{1,12}",
            "[ -~żółćŻ\\\\\n\"]{1,40}",
            0..12,
        )
    ) {
        let mut document = DescriptIon::default();
        let mut expected = Vec::new();
        let mut taken = std::collections::HashSet::new();
        for (name, comment) in &entries {
            let comment = normalize(comment);
            if name.trim() != name || comment.is_empty() || !taken.insert(name.to_lowercase()) {
                continue;
            }
            document.set(name, Some(&comment)).unwrap();
            expected.push((name.clone(), comment));
        }
        let read = parse(&document.to_bytes());
        for (name, comment) in &expected {
            prop_assert_eq!(read.get(name), Some(comment.as_str()), "{}", name);
        }
        prop_assert_eq!(read.comments().len(), expected.len());
    }
}

#[test]
fn folder_comments_update_replaces_only_the_names_read() {
    let before = FolderComments::from_pairs([pair("a", "1"), pair("b", "2")]);
    let found = FolderComments::from_pairs([pair("a", "new")]);
    let after = before.updated(&["a".to_owned(), "c".to_owned()], &found);
    assert_eq!(after.get("a"), Some("new"));
    assert_eq!(after.get("b"), Some("2"));
    let cleared = before.updated(&["a".to_owned()], &FolderComments::default());
    assert_eq!(cleared.get("a"), None);
    assert_eq!(cleared.len(), 1);
}

// ---- the store on a file system -----------------------------------------

fn vfs() -> LocalVfs {
    LocalVfs
}

fn dir_of(path: &Path) -> Location {
    Location::Local(path.to_path_buf())
}

fn cancel() -> CancelToken {
    CancelToken::default()
}

fn set(name: &str, comment: &str) -> CommentChange {
    CommentChange::set(name, comment)
}

#[test]
fn update_creates_the_file_with_a_mark_and_removes_it_when_the_last_comment_goes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    store
        .update(
            &dir,
            &[set("a b.txt", "first"), set("c.txt", "x\ny")],
            &cancel(),
        )
        .unwrap();
    let bytes = fs::read(temp.path().join(FILE_NAME)).unwrap();
    assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert!(bytes.windows(2).any(|pair| pair == b"\r\n"));
    assert!(String::from_utf8_lossy(&bytes).contains("\"a b.txt\" first"));
    // No temporary file is left.
    let names: Vec<_> = fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![OsString::from(FILE_NAME)]);

    let read = store.read(&dir, &cancel()).unwrap();
    assert_eq!(read.get("a b.txt"), Some("first"));
    assert_eq!(read.get("c.txt"), Some("x\ny"));

    store
        .update(
            &dir,
            &[
                CommentChange::clear("a b.txt"),
                CommentChange::clear("c.txt"),
            ],
            &cancel(),
        )
        .unwrap();
    assert!(!temp.path().join(FILE_NAME).exists());
    assert!(store.read(&dir, &cancel()).unwrap().is_empty());
}

#[test]
fn update_keeps_a_file_that_holds_lines_of_other_programs() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join(FILE_NAME), b"; foreign\r\na.txt old\r\n").unwrap();
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    store
        .update(&dir, &[CommentChange::clear("a.txt")], &cancel())
        .unwrap();
    let text = fs::read(temp.path().join(FILE_NAME)).unwrap();
    assert_eq!(&text[3..], b"; foreign\r\n");
}

#[test]
fn an_upper_case_file_is_found_and_kept_under_its_name() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("DESCRIPT.ION"), b"A.TXT dos\r\n").unwrap();
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    assert_eq!(
        store.read(&dir, &cancel()).unwrap().get("a.txt"),
        Some("dos")
    );
    store
        .update(&dir, &[set("a.txt", "new")], &cancel())
        .unwrap();
    let names: Vec<_> = fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from("DESCRIPT.ION")]);
    assert_eq!(
        store.read(&dir, &cancel()).unwrap().get("A.TXT"),
        Some("new")
    );
}

#[test]
fn a_cp1250_file_is_shown_and_rewritten_as_utf8() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join(FILE_NAME), b"a.txt Za\xbf\xf3\xb3\xe6\r\n").unwrap();
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    assert_eq!(
        store.read(&dir, &cancel()).unwrap().get("a.txt"),
        Some("Zażółć")
    );
    store
        .update(&dir, &[set("b.txt", "new")], &cancel())
        .unwrap();
    let bytes = fs::read(temp.path().join(FILE_NAME)).unwrap();
    assert!(
        String::from_utf8(bytes[3..].to_vec())
            .unwrap()
            .contains("a.txt Zażółć")
    );
}

#[test]
fn a_huge_file_is_refused_not_read() {
    let temp = tempfile::tempdir().unwrap();
    let mut file = fs::File::create(temp.path().join(FILE_NAME)).unwrap();
    let line = b"a.txt aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n";
    let mut written = 0_u64;
    while written <= MAX_FILE_BYTES {
        file.write_all(line).unwrap();
        written += line.len() as u64;
    }
    drop(file);
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    assert!(matches!(
        store.read(&dir, &cancel()),
        Err(CommentError::TooLarge)
    ));
    assert!(matches!(
        store.update(&dir, &[set("b", "x")], &cancel()),
        Err(CommentError::TooLarge)
    ));
}

#[test]
fn archives_and_virtual_folders_refuse_changes() {
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    let archive = Location::Archive {
        container: Box::new(Location::local("/x.zip")),
        inner: crate::location::ArchivePath("".into()),
    };
    let virtual_folder = Location::Virtual { id: "v".into() };
    for dir in [archive, virtual_folder] {
        assert!(!store.can_write(&dir));
        assert!(matches!(
            store.update(&dir, &[set("a", "b")], &cancel()),
            Err(CommentError::ReadOnly)
        ));
    }
}

#[test]
fn a_name_that_is_not_utf8_cannot_be_commented_but_clearing_it_is_harmless() {
    let temp = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let dir = dir_of(temp.path());
        let local = vfs();
        let store = DescriptStore::new(&local, CP);
        let odd = OsString::from_vec(vec![b'a', 0xFF]);
        assert!(matches!(
            store.update(&dir, &[CommentChange::set(odd.clone(), "x")], &cancel()),
            Err(CommentError::Name)
        ));
        store
            .update(&dir, &[CommentChange::clear(odd)], &cancel())
            .unwrap();
    }
    assert!(!temp.path().join(FILE_NAME).exists());
}

#[test]
fn the_write_hook_runs_after_each_write_but_not_for_a_removal() {
    let temp = tempfile::tempdir().unwrap();
    let dir = dir_of(temp.path());
    let local = vfs();
    let calls = Cell::new(0);
    let hook = |location: &Location| {
        assert!(matches!(location, Location::Local(path) if path.ends_with(FILE_NAME)));
        calls.set(calls.get() + 1);
    };
    let store = DescriptStore::new(&local, CP).after_write(&hook);
    store.update(&dir, &[set("a", "1")], &cancel()).unwrap();
    store.update(&dir, &[set("b", "2")], &cancel()).unwrap();
    assert_eq!(calls.get(), 2);
    store
        .update(
            &dir,
            &[CommentChange::clear("a"), CommentChange::clear("b")],
            &cancel(),
        )
        .unwrap();
    assert_eq!(calls.get(), 2);
}

/// A file system whose rename refuses to replace a file, as `GVfs` does.
struct NoReplace(LocalVfs);

impl Vfs for NoReplace {
    fn capabilities(&self) -> VfsCaps {
        self.0.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        self.0.info(location)
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.0.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.0.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.0.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.0.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.0.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.0.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        if self.0.stat(to).is_ok() {
            return Err(VfsError::already_exists(to));
        }
        self.0.rename(from, to)
    }
}

#[test]
fn a_file_system_that_does_not_replace_on_rename_still_gets_the_update() {
    let temp = tempfile::tempdir().unwrap();
    let dir = dir_of(temp.path());
    let vfs = NoReplace(LocalVfs);
    let store = DescriptStore::new(&vfs, CP);
    store.update(&dir, &[set("a", "1")], &cancel()).unwrap();
    store
        .update(&dir, &[set("a", "2"), set("b", "3")], &cancel())
        .unwrap();
    let read = store.read(&dir, &cancel()).unwrap();
    assert_eq!((read.get("a"), read.get("b")), (Some("2"), Some("3")));
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

/// A file system that serves only `test://` addresses and refuses local ones,
/// as the client of a server does.
struct OnServer(LocalVfs);

impl OnServer {
    fn address(dir: &Path) -> Location {
        // A path of Windows as an address has it: `/C:/folder`.
        let path = dir.to_string_lossy().replace('\\', "/");
        Location::Remote {
            uri: format!("test://host/{}", path.trim_start_matches('/')),
        }
    }

    fn local(location: &Location) -> Result<Location, VfsError> {
        match location {
            Location::Remote { uri } => uri
                .strip_prefix(if cfg!(windows) {
                    "test://host/"
                } else {
                    "test://host"
                })
                .map(Location::local)
                .ok_or(VfsError::Unsupported),
            _ => Err(VfsError::Unsupported),
        }
    }

    fn remote(mut entry: Entry) -> Entry {
        if let Location::Local(path) = &entry.location {
            entry.location = Self::address(path);
        }
        entry
    }
}

impl Vfs for OnServer {
    fn capabilities(&self) -> VfsCaps {
        self.0.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        Self::local(location).map_or_else(
            |_| FsInfo::basic(VfsCaps::empty()),
            |location| self.0.info(&location),
        )
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.0
            .read_dir(&Self::local(location)?, cancel, &mut |entries| {
                sink(entries.into_iter().map(Self::remote).collect());
            })
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.0.stat(&Self::local(location)?).map(Self::remote)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.0.open_read(&Self::local(location)?)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.0.open_write(&Self::local(location)?, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.0.create_dir(&Self::local(location)?)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.0.remove(&Self::local(location)?, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.0.rename(&Self::local(from)?, &Self::local(to)?)
    }
}

#[test]
fn a_file_that_replaces_one_on_another_file_system_is_not_a_failure() {
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir().unwrap();
    let registry = VfsRegistry::default();
    registry.register_scheme("test", Arc::new(OnServer(LocalVfs)));
    let sync = CommentSync::new(CommentStorage::DescriptIon, CP);
    let finish = |from: &Location, to: &Location| {
        let mut batch = CommentBatch::new(Some(sync));
        batch.copied(from, to, true);
        batch.finish(&registry, &cancel())
    };
    let local = Location::local(here.path().join("a"));
    let server = OnServer::address(&there.path().join("a"));

    // To the server: neither place has comments.
    assert_eq!(finish(&local, &server), None);
    // The server's file had one: it goes with the replaced file.
    fs::write(there.path().join(FILE_NAME), "a old\r\nb kept\r\n").unwrap();
    assert_eq!(finish(&local, &server), None);
    assert_eq!(
        comments_of(&fs::read(there.path().join(FILE_NAME)).unwrap()),
        [pair("b", "kept")]
    );
    // And from the server.
    fs::write(here.path().join(FILE_NAME), "a old\r\n").unwrap();
    assert_eq!(finish(&server, &local), None);
    assert!(!here.path().join(FILE_NAME).exists());
}

#[test]
fn a_comment_that_cannot_be_written_on_the_server_is_still_told() {
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir().unwrap();
    let registry = VfsRegistry::default();
    registry.register_scheme("test", Arc::new(OnServer(LocalVfs)));
    fs::write(here.path().join(FILE_NAME), "a about a\r\n").unwrap();
    // A folder in the way of the server's comment file.
    fs::create_dir_all(there.path().join(FILE_NAME).join("full")).unwrap();
    let mut batch = CommentBatch::new(Some(CommentSync::new(CommentStorage::DescriptIon, CP)));
    batch.copied(
        &Location::local(here.path().join("a")),
        &OnServer::address(&there.path().join("a")),
        false,
    );
    assert!(batch.finish(&registry, &cancel()).is_some());
}

#[test]
fn transfer_moves_and_copies_comments_in_one_write_per_folder() {
    let temp = tempfile::tempdir().unwrap();
    let from = temp.path().join("from");
    let to = temp.path().join("to");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    fs::write(
        from.join(FILE_NAME),
        b"a.txt about a\r\nb.txt about b\r\nc.txt about c\r\n",
    )
    .unwrap();
    fs::write(to.join(FILE_NAME), b"old.txt keep me\r\n").unwrap();
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    let item = |name: &str, to_name: &str, remove_source| CommentMove {
        from_dir: dir_of(&from),
        from_name: name.into(),
        to_dir: dir_of(&to),
        to_name: to_name.into(),
        remove_source,
        replaces: false,
    };
    transfer(
        &store,
        &[
            item("a.txt", "a.txt", true),
            item("b.txt", "renamed b.txt", false),
            item("none.txt", "none.txt", true),
        ],
        &cancel(),
    )
    .unwrap();
    let source = store.read(&dir_of(&from), &cancel()).unwrap();
    assert_eq!(source.get("a.txt"), None, "moved away");
    assert_eq!(source.get("b.txt"), Some("about b"), "copied, stays");
    assert_eq!(source.get("c.txt"), Some("about c"));
    let target = store.read(&dir_of(&to), &cancel()).unwrap();
    assert_eq!(target.get("a.txt"), Some("about a"));
    assert_eq!(target.get("renamed b.txt"), Some("about b"));
    assert_eq!(target.get("old.txt"), Some("keep me"));
    assert_eq!(target.get("none.txt"), None);
}

#[test]
fn transfer_within_a_folder_renames_the_entry() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join(FILE_NAME), b"a.txt about a\r\n").unwrap();
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    transfer(
        &store,
        &[CommentMove {
            from_dir: dir.clone(),
            from_name: "a.txt".into(),
            to_dir: dir.clone(),
            to_name: "b.txt".into(),
            remove_source: true,
            replaces: false,
        }],
        &cancel(),
    )
    .unwrap();
    let read = store.read(&dir, &cancel()).unwrap();
    assert_eq!(
        (read.get("a.txt"), read.get("b.txt")),
        (None, Some("about a"))
    );
}

// ---- extended attributes ---------------------------------------------------

#[cfg(target_os = "linux")]
#[test]
fn an_extended_attribute_keeps_a_comment_where_the_file_system_allows() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let file = temp.path().join("a.txt");
    fs::write(&file, b"x").unwrap();
    match xattr::write(&file, Some("hello\nthere")) {
        Ok(()) => {
            assert_eq!(xattr::read(&file).unwrap().as_deref(), Some("hello\nthere"));
            let table = xattr::read_names(temp.path(), &[OsString::from("a.txt")]);
            assert_eq!(table.get("a.txt"), Some("hello\nthere"));
            xattr::write(&file, None).unwrap();
            assert_eq!(xattr::read(&file).unwrap(), None);
            // Removing what is not there is fine.
            xattr::write(&file, Some("")).unwrap();
        }
        // tmpfs of an old kernel or a container without user xattrs.
        Err(error) => eprintln!("skipped: no user extended attributes here ({error})"),
    }
    assert_eq!(
        xattr::read(&temp.path().join("missing")).unwrap_or(None),
        None
    );
}

// ---- case-folding and the files of the folder -----------------------------

#[test]
fn an_entry_of_another_file_is_not_taken_for_a_name_of_other_case() {
    let mut document = parse(b"A.txt about the capital\r\n");
    let files = |name: &str| name == "A.txt" || name == "a.txt";
    // Both files exist: `a.txt` has no comment of its own.
    assert_eq!(document.get_among("a.txt", &files), None);
    assert_eq!(
        document.get_among("A.txt", &files),
        Some("about the capital")
    );
    document
        .set_among("a.txt", Some("about the small"), &files)
        .unwrap();
    assert_eq!(
        document.get("A.txt"),
        Some("about the capital"),
        "untouched"
    );
    assert_eq!(document.get("a.txt"), Some("about the small"));
    document.set_among("a.txt", None, &files).unwrap();
    assert_eq!(
        document.get("A.txt"),
        Some("about the capital"),
        "still there"
    );
    assert_eq!(document.get_among("a.txt", &files), None);
}

#[test]
fn an_entry_of_other_case_still_serves_a_file_that_has_only_that_case() {
    // DOS wrote the name in capitals; the only file is `readme.txt`.
    let mut document = parse(b"README.TXT from DOS\r\n");
    let files = |name: &str| name == "readme.txt";
    assert_eq!(document.get_among("readme.txt", &files), Some("from DOS"));
    document
        .set_among("readme.txt", Some("changed"), &files)
        .unwrap();
    assert_eq!(
        document.comments(),
        vec![("README.TXT", "changed")],
        "same entry"
    );
}

#[test]
fn needs_siblings_only_when_the_answer_depends_on_them() {
    let document = parse(b"A.txt x\r\nb.txt y\r\n");
    assert!(document.needs_siblings("a.txt"));
    assert!(!document.needs_siblings("A.txt"), "exact entry");
    assert!(!document.needs_siblings("c.txt"), "no entry at all");
}

#[test]
fn the_store_keeps_the_comments_of_a_and_a_apart() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("A.txt"), b"1").unwrap();
    let small = temp.path().join("a.txt");
    // A file system that ignores case cannot hold both: nothing to test there.
    fs::write(&small, b"2").unwrap();
    if fs::read(temp.path().join("A.txt")).unwrap() != b"1" {
        return;
    }
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    store
        .update(&dir, &[set("A.txt", "capital")], &cancel())
        .unwrap();
    store
        .update(&dir, &[set("a.txt", "small")], &cancel())
        .unwrap();
    let read = store.read(&dir, &cancel()).unwrap();
    assert_eq!(read.get("A.txt"), Some("capital"));
    let files = store.file_names(&dir, &cancel());
    let shown = read.among_files(&|name| files.contains(name));
    assert_eq!(shown.get("A.txt"), Some("capital"));
    assert_eq!(shown.get("a.txt"), Some("small"));
    // Clearing one leaves the other, and a file without an entry shows none.
    store
        .update(&dir, &[CommentChange::clear("a.txt")], &cancel())
        .unwrap();
    let read = store.read(&dir, &cancel()).unwrap();
    let shown = read.among_files(&|name| files.contains(name));
    assert_eq!(shown.get("A.txt"), Some("capital"));
    assert_eq!(shown.get("a.txt"), None, "A.txt's comment is not a.txt's");
}

#[test]
fn a_change_that_changes_nothing_leaves_the_file_alone() {
    let temp = tempfile::tempdir().unwrap();
    // Not UTF-8 and not canonical: a rewrite would change the bytes.
    let original = b"a.txt Za\xbf\xf3\r\n  \r\n";
    fs::write(temp.path().join(FILE_NAME), original).unwrap();
    let dir = dir_of(temp.path());
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    store
        .update(&dir, &[CommentChange::clear("missing.txt")], &cancel())
        .unwrap();
    assert_eq!(fs::read(temp.path().join(FILE_NAME)).unwrap(), original);
}

// ---- serialised writes ----------------------------------------------------

#[test]
fn saves_to_one_folder_from_many_threads_lose_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let dir = dir_of(temp.path());
    let threads = 8;
    let per_thread = 12;
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let dir = dir.clone();
            scope.spawn(move || {
                let local = vfs();
                let store = DescriptStore::new(&local, CP);
                for index in 0..per_thread {
                    let name = format!("file-{thread}-{index}.txt");
                    store
                        .update(
                            &dir,
                            &[set(&name, &format!("comment {thread} {index}"))],
                            &cancel(),
                        )
                        .unwrap();
                }
            });
        }
    });
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    let read = store.read(&dir, &cancel()).unwrap();
    assert_eq!(read.len(), threads * per_thread, "no update was lost");
    for thread in 0..threads {
        for index in 0..per_thread {
            assert_eq!(
                read.get(&format!("file-{thread}-{index}.txt")),
                Some(format!("comment {thread} {index}").as_str())
            );
        }
    }
}

#[test]
fn a_transfer_and_a_save_in_the_same_folder_both_land() {
    let temp = tempfile::tempdir().unwrap();
    let dir = dir_of(temp.path());
    fs::write(temp.path().join(FILE_NAME), b"a.txt first\r\n").unwrap();
    std::thread::scope(|scope| {
        for round in 0..20 {
            let saving = dir.clone();
            scope.spawn(move || {
                let local = vfs();
                let store = DescriptStore::new(&local, CP);
                store
                    .update(
                        &saving,
                        &[set(&format!("saved-{round}.txt"), "saved")],
                        &cancel(),
                    )
                    .unwrap();
            });
            let dir = dir.clone();
            scope.spawn(move || {
                let local = vfs();
                let store = DescriptStore::new(&local, CP);
                let moved = CommentMove {
                    from_dir: dir.clone(),
                    from_name: "a.txt".into(),
                    to_dir: dir,
                    to_name: format!("copy-{round}.txt").into(),
                    remove_source: false,
                    replaces: false,
                };
                transfer(&store, &[moved], &cancel()).unwrap();
            });
        }
    });
    let local = vfs();
    let read = DescriptStore::new(&local, CP)
        .read(&dir, &cancel())
        .unwrap();
    assert_eq!(read.len(), 1 + 20 + 20);
}

// ---- transfer details -----------------------------------------------------

#[test]
fn a_replaced_file_without_a_comment_loses_the_comment_of_its_name() {
    let temp = tempfile::tempdir().unwrap();
    let (from, to) = (temp.path().join("from"), temp.path().join("to"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(to.join(FILE_NAME), b"a.txt old\r\nb.txt keep\r\n").unwrap();
    let local = vfs();
    let store = DescriptStore::new(&local, CP);
    let item = |name: &str, replaces| CommentMove {
        from_dir: dir_of(&from),
        from_name: name.into(),
        to_dir: dir_of(&to),
        to_name: name.into(),
        remove_source: false,
        replaces,
    };
    transfer(
        &store,
        &[item("a.txt", true), item("b.txt", false)],
        &cancel(),
    )
    .unwrap();
    let read = store.read(&dir_of(&to), &cancel()).unwrap();
    assert_eq!(read.get("a.txt"), None);
    assert_eq!(read.get("b.txt"), Some("keep"), "a merge keeps it");
}
