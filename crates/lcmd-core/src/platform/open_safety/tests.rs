use std::ffi::OsStr;

use proptest::prelude::*;

use super::*;

const PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.JS;.FOO";

fn head(kind: SafeType) -> &'static [u8] {
    match kind {
        SafeType::Png => b"\x89PNG\r\n\x1a\n....",
        SafeType::Jpeg => b"\xff\xd8\xff\xe0....",
        SafeType::Gif => b"GIF89a....",
        SafeType::Webp => b"RIFF\x10\0\0\0WEBPVP8 ",
        SafeType::Bmp => b"BM\x40\0\0\0\0\0\0\0....",
        SafeType::Tiff => b"II*\0\x08\0\0\0",
        SafeType::Avif => b"\0\0\0\x1cftypavif....",
        SafeType::Heif => b"\0\0\0\x1cftypheic....",
        SafeType::Pdf => b"%PDF-1.7\n....",
        SafeType::Text => b"Hello, this is text.\nMore of it.\n",
        SafeType::Mp3 => b"ID3\x04\0\0....",
        SafeType::Flac => b"fLaC....",
        SafeType::Ogg => b"OggS\0\x02....",
        SafeType::Wav => b"RIFF\x10\0\0\0WAVEfmt ",
        SafeType::Mp4 => b"\0\0\0\x18ftypisom....",
        SafeType::Matroska => b"\x1a\x45\xdf\xa3....",
        SafeType::Avi => b"RIFF\x10\0\0\0AVI LIST",
    }
}

fn class(name: &str) -> NameClass {
    classify_name(OsStr::new(name), PATHEXT)
}

/// Whether a file of this name and content in an archive opens at once, with
/// the question on.
fn at_once(name: &str, content: &[u8]) -> bool {
    let class = class(name);
    ask_before_unpacking(class, true, true).is_none()
        && after_unpacking(class, check_content(class, content).unwrap(), true, true)
            == Unasked::OpenSafe
}

#[test]
fn every_listed_type_opens_at_once_when_name_and_content_agree() {
    for &(extension, kind) in SAFE {
        for name in [
            format!("file.{extension}"),
            format!("A File (2).{}", extension.to_uppercase()),
            format!("v1.2.final.{extension}"),
        ] {
            assert!(at_once(&name, head(kind)), "{name}");
        }
    }
}

#[test]
fn content_of_another_type_asks() {
    for &(extension, kind) in SAFE {
        let name = format!("file.{extension}");
        for &(_, other) in SAFE {
            // Names of one container cannot be told apart by these readers.
            if other == kind || kind == SafeType::Text {
                continue;
            }
            if matches!(
                (kind, other),
                (SafeType::Mp4, SafeType::Avif | SafeType::Heif)
            ) {
                continue;
            }
            assert!(!at_once(&name, head(other)), "{name} with {other:?}");
        }
        assert_eq!(at_once(&name, b""), kind == SafeType::Text, "{name} empty");
    }
}

#[test]
fn text_must_be_text_all_through() {
    assert!(at_once("a.txt", b""));
    assert!(at_once("a.log", b"\xef\xbb\xbfhello"));
    for content in [
        &b"#!/bin/sh\nrm -rf x\n"[..],
        b"\xef\xbb\xbf#!/bin/sh\n",
        b"text\0more",
        b"MZ and then some",
        b"\x7fELF\x02\x01\x01",
        b"  \n[Desktop Entry]\nExec=x\n",
        b"# comment\n[Desktop Entry]\nExec=x\n",
    ] {
        assert!(!at_once("a.txt", content), "{content:?}");
    }
    // Far behind the head, and split over two reads.
    for offset in [1000, 64 + 64 * 1024 - 5] {
        let mut text = vec![b'a'; offset];
        text.extend_from_slice(DESKTOP_ENTRY);
        assert!(!at_once("a.txt", &text), "{offset}");
        let mut text = vec![b'a'; offset];
        text.push(0);
        assert!(!at_once("a.txt", &text), "{offset}");
    }
    let long = vec![b'a'; usize::try_from(TEXT_LIMIT).unwrap() + 1];
    assert!(!at_once("a.txt", &long));
}

#[test]
fn programs_scripts_and_shortcuts_ask_even_with_the_question_off() {
    for name in [
        "setup.exe",
        "SETUP.EXE",
        "run.sh",
        "tool.py",
        "a.desktop",
        "x.AppImage",
        "a.lnk",
        "a.url",
        "a.jar",
        "a.ps1",
        "a.scr",
        "a.hta",
        "a.foo",
        // Double extensions.
        "photo.jpg.exe",
        "report.pdf.desktop",
        "photo.jpg                                   .bat",
        // Dots and spaces Windows drops.
        "setup.exe.",
        "setup.exe ",
        "setup.exe. . ",
        // Right-to-left override: shows as "annexe.txt".
        "ann\u{202e}txt.exe",
        "readme\u{202e}fdp.txt",
        "line\nbreak.txt",
        // NTFS streams.
        "readme.txt:evil.exe",
        "evil.exe:readme.txt",
        "evil.exe::$DATA",
    ] {
        assert_eq!(class(name), NameClass::Program, "{name:?}");
        assert_eq!(
            ask_before_unpacking(class(name), false, true),
            Some(Ask { may_stop: false }),
            "{name:?}"
        );
    }
    // Content that runs, under a harmless or unknown name.
    for name in ["a.txt", "a.jpg", "noextension", "a.odt"] {
        for content in [&b"#!/bin/sh\n"[..], b"\x7fELF\x02\x01\x01", b"MZ\x90\0"] {
            let class = class(name);
            let content = check_content(class, content).unwrap();
            assert_eq!(content, Content::Program);
            assert_eq!(
                after_unpacking(class, content, false, true),
                Unasked::Ask(Ask { may_stop: false }),
                "{name}"
            );
        }
    }
}

#[test]
fn any_doubt_about_a_name_asks() {
    for name in [
        "page.html",
        "image.svg",
        "letter.docx",
        "letter.odt",
        "sheet.xlsm",
        "archive.zip",
        "unknown.xyz",
        "noextension",
        ".txt",
        "a.txt.",
        "a.txt ",
        "a.txt:stream",
        "setup.exe.txt",
        "a.sh .txt",
        "a\u{200b}.txt",
        "a.t\u{ad}xt",
        "dir\\a.txt",
        "con.txt",
        "COM1.log",
    ] {
        assert!(
            !matches!(class(name), NameClass::Safe(_)),
            "{name:?}: {:?}",
            class(name)
        );
        assert!(!at_once(name, head(SafeType::Text)), "{name:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let name = OsStr::from_bytes(b"a\xff.txt");
        assert_eq!(classify_name(name, ""), NameClass::Other);
    }
}

#[test]
fn the_setting_and_the_source_decide_the_rest() {
    let other = class("a.odt");
    assert_eq!(
        ask_before_unpacking(other, true, true),
        Some(Ask { may_stop: true })
    );
    assert_eq!(ask_before_unpacking(other, false, true), None);
    assert_eq!(
        after_unpacking(other, Content::Differs, false, true),
        Unasked::Open
    );
    // A copy from elsewhere than an archive is not opened at once.
    let text = class("a.txt");
    assert_eq!(
        ask_before_unpacking(text, true, false),
        Some(Ask { may_stop: true })
    );
    assert_eq!(
        after_unpacking(text, Content::Agrees, false, false),
        Unasked::Open
    );
    assert_eq!(
        after_unpacking(text, Content::Differs, true, true),
        Unasked::Ask(Ask { may_stop: true })
    );
}

proptest! {
    /// Whatever the name and the content: only a listed extension with its own
    /// content opens at once.
    #[test]
    fn nothing_outside_the_list_opens_at_once(
        name in prop_oneof![
            any::<String>(),
            "[a-z .:\u{202e}\u{200b}]{0,12}(\\.[a-zA-Z0-9]{0,5}){0,3}[. ]{0,2}",
        ],
        content in prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..200),
            proptest::sample::select(SAFE).prop_map(|(_, kind)| head(kind).to_vec()),
        ],
    ) {
        if at_once(&name, &content) {
            let (_, extension) = name.rsplit_once('.').unwrap();
            let kind = SAFE
                .iter()
                .find(|(safe, _)| extension.eq_ignore_ascii_case(safe))
                .map(|&(_, kind)| kind)
                .expect("an extension of the list");
            prop_assert!(!name.chars().any(|c| disguises(c) || invisible(c) || c == ':'));
            prop_assert!(!is_program_content(&content));
            if kind == SafeType::Text {
                prop_assert!(!content.contains(&0));
            } else {
                prop_assert!(matches_magic(kind, &content));
            }
            for part in name.split('.').skip(1) {
                prop_assert!(!is_program_extension(&part.trim().to_lowercase(), PATHEXT));
            }
        }
    }
}
