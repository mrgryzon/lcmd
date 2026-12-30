use super::*;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn request(kind: Kind, paths: &[&str]) -> Result<Request, Refusal> {
    let paths = paths.iter().map(|path| wide(path)).collect();
    Request::new(kind, Anchor::Pointer, paths)
}

#[test]
fn items_of_one_folder_have_a_menu() {
    for paths in [
        &[r"C:\a.txt"][..],
        &[r"C:\dir\a.txt", r"C:\dir\with space", r"C:\dir\.hidden"],
        &[r"\\server\share\a.txt"],
        &[r"\\wsl.localhost\Ubuntu\etc\hostname"],
        &[r"C:\zażółć\日本.txt"],
    ] {
        assert!(request(Kind::Items, paths).is_ok(), "{paths:?}");
    }
    let long = format!(r"C:\{}\a.txt", "d".repeat(400));
    assert!(request(Kind::Items, &[&long]).is_ok());
}

#[test]
fn what_the_shell_would_read_differently_has_none() {
    for path in [
        "",
        "a.txt",
        r"dir\a.txt",
        r"\dir\a.txt",
        r"C:a.txt",
        r"C:\",
        r"C:\dir\",
        r"C:\dir\\a.txt",
        r"C:/dir/a.txt",
        r"C:\dir\name.",
        r"C:\dir\name ",
        r"C:\dir.\a.txt",
        r"C:\dir\..\a.txt",
        r"C:\dir\a.txt:stream",
        r"C:\dir\a?.txt",
        "C:\\dir\\a\nb",
        "C:\\dir\\a\0b",
        r"\\?\C:\dir\a.txt",
        r"\\.\C:\dir\a.txt",
        r"\\?\UNC\server\share\a.txt",
        r"\\server\share",
        r"\\server",
        "1:\\a.txt",
        "::{645FF040-5081-101B-9F08-00AA002F954E}",
        "http://example.org/a",
        "shell:startup",
    ] {
        assert_eq!(
            request(Kind::Items, &[path]),
            Err(Refusal::Path),
            "{path:?}"
        );
    }
    let endless = format!(r"C:\{}", "a".repeat(MAX_PATH_UNITS));
    assert_eq!(request(Kind::Items, &[&endless]), Err(Refusal::Path));
    // One bad name among good ones.
    assert_eq!(
        request(Kind::Items, &[r"C:\a", r"C:\b."]),
        Err(Refusal::Path)
    );
}

#[test]
fn items_of_several_folders_have_none() {
    assert_eq!(
        request(Kind::Items, &[r"C:\one\a", r"C:\two\b"]),
        Err(Refusal::DifferentFolders)
    );
    assert_eq!(request(Kind::Items, &[]), Err(Refusal::NoPaths));
}

#[test]
fn a_folder_has_a_menu_of_its_own() {
    for path in [
        r"C:\",
        r"C:\dir",
        r"C:\dir\sub",
        r"\\server\share",
        r"\\server\share\dir",
    ] {
        assert!(request(Kind::Background, &[path]).is_ok(), "{path}");
    }
    for path in [
        "",
        "C:",
        r"C:\dir\",
        r"C:\dir.",
        r"\\server",
        r"\\server\share\",
        r"\\?\C:\dir",
        "/tmp",
    ] {
        assert_eq!(
            request(Kind::Background, &[path]),
            Err(Refusal::Path),
            "{path:?}"
        );
    }
    assert!(request(Kind::Background, &[r"C:\a", r"C:\b"]).is_err());
}

#[test]
fn commands_start_in_the_folder_of_the_items() {
    let folder = |kind, path| String::from_utf16(request(kind, &[path]).unwrap().folder()).unwrap();
    assert_eq!(folder(Kind::Items, r"C:\a.txt"), r"C:\");
    assert_eq!(folder(Kind::Items, r"C:\dir\a.txt"), r"C:\dir");
    assert_eq!(folder(Kind::Items, r"\\srv\share\a"), r"\\srv\share");
    assert_eq!(folder(Kind::Background, r"C:\dir"), r"C:\dir");
}

#[test]
fn a_request_arrives_as_it_was_sent() {
    // A name that is not valid Unicode, which Windows allows.
    let mut odd = wide(r"C:\dir\");
    odd.extend([0xD800, 0x0061]);
    for anchor in [
        Anchor::Pointer,
        Anchor::Window {
            handle: -5,
            x: -20,
            y: 3000,
        },
    ] {
        let sent =
            Request::new(Kind::Items, anchor, vec![odd.clone(), wide(r"C:\dir\ż ż")]).unwrap();
        let read = Request::read(&mut sent.encode().as_slice()).unwrap();
        assert_eq!(read, sent);
    }
    let sent = request(Kind::Background, &[r"C:\"]).unwrap();
    assert_eq!(Request::read(&mut sent.encode().as_slice()).unwrap(), sent);
}

#[test]
fn a_damaged_request_is_refused() {
    let whole = request(Kind::Items, &[r"C:\dir\a", r"C:\dir\b"])
        .unwrap()
        .encode();
    for length in 0..whole.len() {
        assert!(Request::read(&mut &whole[..length]).is_err(), "{length}");
    }
    let changed = |at: usize, bytes: &[u8]| {
        let mut copy = whole.clone();
        copy[at..at + bytes.len()].copy_from_slice(bytes);
        Request::read(&mut copy.as_slice())
    };
    assert!(changed(0, b"X").is_err());
    assert!(changed(8, &[7]).is_err());
    // More paths, and a longer one, than there may be.
    assert!(changed(25, &u32::MAX.to_le_bytes()).is_err());
    assert!(changed(29, &u32::MAX.to_le_bytes()).is_err());
    // A path that does not pass: a slash for the first backslash.
    assert!(changed(33 + 4, b"/").is_err());
}

#[test]
fn every_message_is_read_back() {
    let messages = [
        Message::Shown,
        Message::Closed,
        Message::Chosen,
        Message::Done,
        Message::Failed(Trouble::Request, 0),
        Message::Failed(Trouble::Items, 0x8007_0002),
        Message::Failed(Trouble::Menu, 1),
        Message::Failed(Trouble::Foreground, 0),
        Message::Failed(Trouble::Command, u32::MAX),
    ];
    let mut reader = Messages::default();
    let mut found = Vec::new();
    for message in messages {
        // A byte at a time: a pipe may split them anywhere.
        for byte in message.encode().into_bytes() {
            found.extend(reader.feed(&[byte]));
        }
    }
    assert_eq!(found, messages);
}

#[test]
fn everything_else_in_the_output_is_ignored() {
    let mut reader = Messages::default();
    let noise: &[&[u8]] = &[
        b"shown\n",
        b"lcmd-shellmenu: \n",
        b"lcmd-shellmenu: shown now\n",
        b"lcmd-shellmenu: started\n",
        b"lcmd-shellmenu: failed\n",
        b"lcmd-shellmenu: failed items\n",
        b"lcmd-shellmenu: failed items zz\n",
        b"lcmd-shellmenu: failed items 123456789\n",
        b"lcmd-shellmenu: failed other 0\n",
        b" lcmd-shellmenu: shown\n",
        b"\xff\xfe\0\n",
        b"\r\n\n",
    ];
    for line in noise {
        assert_eq!(reader.feed(line), [], "{:?}", String::from_utf8_lossy(line));
    }
    // A line without an end is not kept, and the next answer is still found.
    let mut long = b"lcmd-shellmenu: shown".to_vec();
    long.resize(5_000_000, b' ');
    assert_eq!(reader.feed(&long), []);
    assert!(reader.line.len() <= MAX_LINE);
    assert_eq!(reader.feed(b"\nlcmd-shellmenu: done\r\n"), [Message::Done]);
    // An extension printed something without a line break before.
    assert_eq!(reader.feed(b"debug: 1"), []);
    assert_eq!(
        reader.feed(Message::Shown.encode().as_bytes()),
        [Message::Shown]
    );
}

#[cfg(windows)]
#[test]
fn paths_are_spelled_for_the_shell_and_names_are_kept() {
    use std::os::windows::ffi::OsStringExt as _;
    use std::path::{Path, PathBuf};

    for (path, spelled) in [
        (r"C:\", r"C:\"),
        (r"C:\dir\a.txt", r"C:\dir\a.txt"),
        (r"C:\dir\", r"C:\dir"),
        (r"C:/dir/a.txt", r"C:\dir\a.txt"),
        (r"\\?\C:\dir\a.txt", r"C:\dir\a.txt"),
        (r"\\?\C:\", r"C:\"),
        (r"\\srv\share", r"\\srv\share"),
        (r"\\srv\share\", r"\\srv\share"),
        (r"\\srv\share\dir\a", r"\\srv\share\dir\a"),
        (r"\\?\UNC\srv\share\a", r"\\srv\share\a"),
        // Refused later, not changed here.
        (r"\\?\C:\dir\name.", r"C:\dir\name."),
        (r"\\?\C:\dir\name ", r"C:\dir\name "),
    ] {
        assert_eq!(path_units(Path::new(path)), Some(wide(spelled)), "{path}");
    }
    for path in [
        r"dir\a",
        r"C:a.txt",
        r"\dir",
        r"\\.\COM1",
        r"\\?\Volume{1}\a",
    ] {
        assert_eq!(path_units(Path::new(path)), None, "{path}");
    }
    let mut odd = wide(r"C:\dir\");
    odd.extend([0xD800, 0x0061]);
    let path = PathBuf::from(std::ffi::OsString::from_wide(&odd));
    assert_eq!(path_units(&path), Some(odd));
}
