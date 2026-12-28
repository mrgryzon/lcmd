//! `ArchiveVfs::recognises`, behind "Browse inside": a file is recognised by
//! its name or its content, text and random data are not, an unreadable file
//! is an error.

use lcmd_formats::archive::ArchiveVfs;
use lcmd_vfs::{CancelToken, Location};

fn directory(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("lcmd-recognises-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn text_is_not_recognised_but_a_tar_with_any_name_is() {
    let dir = directory("kinds");
    let vfs = ArchiveVfs::default();
    let cancel = CancelToken::default();
    let text = dir.join("notes.txt");
    std::fs::write(&text, "hello, this is not an archive").unwrap();
    assert!(!vfs.recognises(&Location::local(&text), &cancel).unwrap());
    let empty = dir.join("empty.dat");
    std::fs::write(&empty, b"").unwrap();
    assert!(!vfs.recognises(&Location::local(&empty), &cancel).unwrap());
    let random = dir.join("random.dat");
    std::fs::write(
        &random,
        (0..5000u32)
            .map(|n| (n * 7 % 251) as u8)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!vfs.recognises(&Location::local(&random), &cancel).unwrap());
    // A name that says "archive" is enough (the archive layer reports a
    // damaged one when it is opened).
    let named = dir.join("broken.zip");
    std::fs::write(&named, "not a zip").unwrap();
    assert!(vfs.recognises(&Location::local(&named), &cancel).unwrap());
    let missing = dir.join("missing.dat");
    assert!(vfs.recognises(&Location::local(&missing), &cancel).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_zip_without_an_archive_name_is_recognised_by_content() {
    let dir = directory("zip");
    let vfs = ArchiveVfs::default();
    // An empty ZIP: just the end-of-central-directory record.
    let mut bytes = b"PK\x05\x06".to_vec();
    bytes.extend([0; 18]);
    let path = dir.join("data.bin");
    std::fs::write(&path, bytes).unwrap();
    assert!(
        vfs.recognises(&Location::local(&path), &CancelToken::default())
            .unwrap()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
