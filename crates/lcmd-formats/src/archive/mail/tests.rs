use std::fmt::Write as _;
use std::io::{Cursor, Read};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::body::{PartReader, Transfer};
use super::names::{MessageName, UniqueNames};
use super::{MAX_DEPTH, MAX_HEADER, MAX_PARTS, Part, PartKind, Parts, header, mime, names};

fn scan(message: &[u8]) -> Parts {
    mime::scan(message).unwrap()
}

fn read(message: &[u8], part: &Part) -> Vec<u8> {
    let start = usize::try_from(part.start).unwrap();
    let mut contents = Vec::new();
    PartReader::new(Cursor::new(&message[start..]), part)
        .read_to_end(&mut contents)
        .unwrap();
    assert_eq!(contents.len() as u64, part.size, "{part:?}");
    contents
}

/// The names and contents of the parts.
fn parts(message: &[u8]) -> Vec<(String, String)> {
    scan(message)
        .list
        .iter()
        .map(|part| {
            let contents = String::from_utf8_lossy(&read(message, part)).into_owned();
            (part.name.clone(), contents)
        })
        .collect()
}

fn check(message: &[u8], expected: &[(&str, &str)]) {
    let found = parts(message);
    let found: Vec<(&str, &str)> = found
        .iter()
        .map(|(name, contents)| (name.as_str(), contents.as_str()))
        .collect();
    assert_eq!(found, expected, "{}", String::from_utf8_lossy(message));
}

#[test]
fn a_message_without_parts() {
    check(
        b"Subject: a\n\nHello\nyou\n",
        &[("message.txt", "Hello\nyou\n")],
    );
    check(b"Subject: a\r\n\r\nHi\r\n", &[("message.txt", "Hi\r\n")]);
    check(
        b"\n\nFrom ann@example.org Mon Jan  1 00:00:00 2026\nSubject: a\n\nHi",
        &[("message.txt", "Hi")],
    );
    check(
        b"Content-Type: TEXT/HTML; charset=iso-8859-1\nContent-Transfer-Encoding: Quoted-Printable\n\n<p>gr=FC=DFe",
        &[("message.html", "\u{feff}<p>grüße")],
    );
    // Only a header, and a body of nothing.
    check(b"Subject: a\n", &[]);
    check(b"Subject: a\n\n", &[]);
    // A name on the only text does not make it an attachment.
    check(
        b"Content-Type: text/plain; name=body.txt\n\nHi",
        &[("message.txt", "Hi")],
    );
    check(
        b"Content-Type: application/pdf; name=a.pdf\nContent-Transfer-Encoding: base64\n\nSGk=\n",
        &[("a.pdf", "Hi")],
    );
}

const NESTED: &[u8] = b"Subject: all\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"out er\"\r\n\
\r\n\
For old programs.\r\n\
--out er\r\n\
Content-Type: multipart/alternative; boundary=inner\r\n\
\r\n\
--inner\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
z\xc3\xbc\r\n\
--inner\r\n\
Content-Type: text/html; charset=iso-8859-2\r\n\
\r\n\
<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=iso-8859-2\"></head>\xb1\r\n\
--inner--\r\n\
An epilogue.\r\n\
--out er  \r\n\
Content-Type: application/octet-stream\r\n\
Content-Disposition: attachment; filename*0*=UTF-8''%C5%BC; filename*1=\"1.bin\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
AAEC\r\n\
Aw==\r\n\
--out er\r\n\
Content-Type: message/rfc822\r\n\
\r\n\
Subject: =?utf-8?q?Re:_in/ner?=\r\n\
Content-Type: multipart/mixed; boundary=third\r\n\
\r\n\
--third\r\n\
\r\n\
deep\r\n\
--third--\r\n\
--out er--\r\n\
Bye.\r\n";

#[test]
fn parts_in_parts() {
    check(
        NESTED,
        &[
            ("message.txt", "zü"),
            (
                "message.html",
                "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"></head>ą",
            ),
            ("ż1.bin", "\0\u{1}\u{2}\u{3}"),
            (
                "Re_ in_ner.eml",
                "Subject: =?utf-8?q?Re:_in/ner?=\r\nContent-Type: multipart/mixed; boundary=third\r\n\r\n--third\r\n\r\ndeep\r\n--third--",
            ),
        ],
    );
}

#[test]
fn damaged_messages_give_what_can_be_read() {
    let head = "Content-Type: multipart/mixed; boundary=b\n\n";
    // No end, and a part that ends in its header.
    check(
        format!("{head}--b\n\none\n--b\nContent-Type: text/html").as_bytes(),
        &[("message.txt", "one")],
    );
    check(
        format!("{head}--b\n\none\n").as_bytes(),
        &[("message.txt", "one\n")],
    );
    // The boundary never comes, or is not named.
    check(
        format!("{head}Hello\n--c\n").as_bytes(),
        &[("message.txt", "Hello\n--c\n")],
    );
    check(
        b"Content-Type: multipart/mixed\n\nHello",
        &[("message.txt", "Hello")],
    );
    // An inner multipart that is not closed.
    check(
        format!(
            "{head}--b\nContent-Type: multipart/mixed; boundary=c\n\n--c\n\none\n--b\n\ntwo\n--b--"
        )
        .as_bytes(),
        &[("message.txt", "one"), ("message.txt", "two")],
    );
    // No empty line after the header; a line in it that is none.
    check(
        b"Subject: a\nHello there\nyou",
        &[("message.txt", "Hello there\nyou")],
    );
    check(
        b"Subject: a\n>From x\nTo: b\n\nHi",
        &[("message.txt", "Hi")],
    );
    // Damaged encodings.
    check(
        b"Content-Transfer-Encoding: base64\n\nSGVs!bG8\n",
        &[("message.txt", "Hello")],
    );
    check(
        b"Content-Transfer-Encoding: quoted-printable\n\na=\nb=3D=zz=4 \t\nc = \nd=4",
        &[("message.txt", "ab==zz=4\nc d=4")],
    );
    check(
        b"Content-Transfer-Encoding: x-strange\nContent-Type: text/plain; charset=x-none\n\n\xfc",
        &[("message.txt", "ü")],
    );
}

#[test]
fn pages_say_the_character_set_they_have() {
    let page = |header: &str, page: &[u8]| {
        let mut message = format!("Content-Type: text/html{header}\n\n").into_bytes();
        message.extend_from_slice(page);
        parts(&message).remove(0).1
    };
    for (header, html, expected) in [
        (
            "",
            &b"<meta charset=windows-1250>\xb9"[..],
            "<meta charset=utf-8>ą",
        ),
        (
            "; charset=koi8-r",
            b"<META Charset = 'x'>\xf0",
            "<META Charset = 'utf-8'>П",
        ),
        (
            "",
            b"<meta charset=\"utf-16\">a",
            "<meta charset=\"utf-8\">a",
        ),
        (
            "; charset=iso-8859-1",
            b"<?xml version='1.0' encoding='iso-8859-1'?><meta name=charset>\xe4",
            "<?xml version='1.0' encoding='utf-8'?><meta name=charset>ä",
        ),
        (
            "",
            b"<!-- <meta charset=koi8-r> -->\xe4",
            "\u{feff}<!-- <meta charset=koi8-r> -->ä",
        ),
        ("; charset=utf-8", b"\xef\xbb\xbfa", "\u{feff}a"),
        (
            "; charset=iso-2022-jp",
            b"\x1b$BF|K\\\x1b(B",
            "\u{feff}日本",
        ),
    ] {
        assert_eq!(page(header, html), expected, "{header} {html:?}");
    }
    // Longer than what is looked at.
    let mut long = b"<meta charset=iso-8859-1>".to_vec();
    long.resize(100_000, 0xe4);
    let read = page("", &long);
    assert_eq!(read.chars().filter(|&ch| ch == 'ä').count(), 100_000 - 25);
    assert!(read.starts_with("<meta charset=utf-8>ä"));
}

#[test]
fn limits() {
    // Too deep.
    let mut deep = String::new();
    for level in 0..MAX_DEPTH + 5 {
        let _ = write!(
            deep,
            "Content-Type: multipart/mixed; boundary=b{level}x\n\n--b{level}x\n"
        );
    }
    let found = scan(deep.as_bytes());
    assert_eq!((found.list.len(), found.omitted), (0, 1));
    // Too many.
    let mut many = "Content-Type: multipart/mixed; boundary=b\n\n".to_owned();
    many.push_str(&"--b\nContent-Type: a/b\n\nx\n".repeat(MAX_PARTS + 7));
    let found = scan(many.as_bytes());
    assert_eq!((found.list.len(), found.omitted), (MAX_PARTS, 7));
    // A header that is too long: the start is kept, and the body found.
    let long = format!(
        "Subject: a\n{}\nbody",
        "X-Fill: aaaaaaaaaaaaaaaaaaaaaaaa\n".repeat(20_000)
    );
    let found = scan(long.as_bytes());
    assert!(found.header.len() <= MAX_HEADER && found.header_cut);
    assert_eq!(read(long.as_bytes(), &found.list[0]), b"body");
    // One line without an end.
    let line = format!("Subject: a\n\n{}", "ä".repeat(300_000));
    assert_eq!(parts(line.as_bytes())[0].1, "ä".repeat(300_000));
}

#[test]
fn headers_become_text() {
    let raw = b"Subject: =?iso-8859-1?q?Gr=FC=DFe?=\r\n =?utf-8?b?IPCf?= =?utf-8?b?mIA=?=\r\nX-Raw: \xfcber\r\n\
        X-Evil: =?utf-8?q?a=0AFrom:_x?=\r\nnot a field\r\nTo:\r\n\tann@example.org\r\n";
    assert_eq!(
        header::as_text(raw, false),
        "Subject: Grüße 😀\nX-Raw: über\nX-Evil: a From: x\nTo: ann@example.org\n"
    );
    assert_eq!(header::value(raw, "to").unwrap(), "ann@example.org");
}

#[test]
fn dates() {
    for (text, seconds) in [
        ("Tue, 14 Nov 2023 23:13:20 +0100", 1_700_000_000),
        ("Tue, 14 Nov 2023 23:13:20 +0100 (CET)", 1_700_000_000),
        ("14 Nov 23 22:13 GMT", 1_699_999_980),
        ("Tue,14 November 2023 17:13:20 EST", 1_700_000_000),
        ("Thu, 1 Jan 70 00:00:01", 1),
        ("Thu, 1 Jan 1970 00:00:00 -0000", 0),
    ] {
        assert_eq!(
            header::date(text),
            Some(UNIX_EPOCH + Duration::from_secs(seconds)),
            "{text}"
        );
    }
    for text in [
        "",
        "yesterday",
        "Tue, 14 Nov",
        "99 Nov 2023 1:2:3",
        "1 Foo 2023 1:2",
        "1 Jan 1969 00:00",
        "1 Jan 99999 1:2",
        "1 Jan 2023 25:00",
        "1 Ja\u{17c} 2023 1:2",
    ] {
        assert_eq!(header::date(text), None, "{text:?}");
    }
}

#[test]
fn names_of_files_that_are_messages() {
    use MessageName::{InMaildir, Message};
    for (name, expected) in [
        ("a.eml", Some(Message)),
        ("A.EML", Some(Message)),
        (".eml", None),
        ("Offer.MSG", Some(MessageName::Outlook)),
        ("a.oft", Some(MessageName::Outlook)),
        (".msg", None),
        ("a.msgs", None),
        ("eml", None),
        ("ż.em", None),
        ("1700000000.M1P2.host,S=1234:2,S", Some(Message)),
        // As a member of an archive is named on Windows.
        ("1700000000.M1P2.host,S=1234\u{FF1A}2,S", Some(Message)),
        ("1700000000.M1P2.host\u{FF1A}2,S", Some(Message)),
        (
            "1256386342.M185761P70893.host.example.org,S=1574,W=1623:2,ST",
            Some(Message),
        ),
        ("1700000000.M1P2.host,S=1234", Some(Message)),
        ("1700000000.m1p2.host,s=1234:2,", Some(Message)),
        ("1700000000.M1P2.host:2,Sab", Some(Message)),
        ("1700000000.M1P2.host;2,S", Some(Message)),
        ("1700000000.M1P2.host", Some(InMaildir)),
        ("1700000000.12_3.host", Some(InMaildir)),
        ("1700000000.backup.txt", Some(InMaildir)),
        // Archives and images named after a time.
        ("1700000000.backup.tar.gz", None),
        ("1700000000.site.ZIP", None),
        ("1700000000.db.gz", None),
        ("1700000000.disk.img", None),
        ("1700000000.x.iso", None),
        ("1700000000.part.7z.001", None),
        ("1700000000.core.snap", None),
        ("1700000000.boot.vfd", None),
        ("1700000000.a.tar.gz:2,S", Some(Message)),
        ("1700000000.txt", None),
        ("1700000000", None),
        ("170.M1P2.host:2,S", None),
        ("notes.M1P2.host:2,S", None),
        ("1700000000..host:2,S", None),
        ("dovecot.index.cache", None),
        ("", None),
    ] {
        assert_eq!(MessageName::of(name), expected, "{name}");
    }
}

#[test]
fn content_of_messages() {
    for message in [
        &b"Return-Path: <a@b>\nReceived: x"[..],
        b"\r\nFrom a@b Mon\r\nX-Spam: no\r\n folded\r\nSubject: x\r\n",
        b"\xef\xbb\xbfDate: x",
        b"\x1f\x8b\x08",
        b"CRYPTED\x03\x07\x02",
        b"Dovecot-LZ4\x0d\x2a\x9b\xc5\0\x01\0\0",
    ] {
        assert!(names::is_message(message), "{message:?}");
    }
    for other in [
        &b""[..],
        b"Dear Ann,\nSubject: x\n",
        b"key: value\nother: value\n",
        b"key: value\n\nSubject: x\n",
        b"%PDF-1.7\n",
        b"\0\0\0\0",
    ] {
        assert!(!names::is_message(other), "{other:?}");
    }
}

#[test]
fn names_of_attachments_are_safe() {
    for (given, name) in [
        ("a.pdf", "a.pdf"),
        ("C:\\Users\\ann\\a.pdf", "a.pdf"),
        ("../../etc/passwd", "passwd"),
        ("/etc/passwd", "passwd"),
        ("Offer 12/2023.pdf", "Offer 12_2023.pdf"),
        ("a/../../b", "a_.._.._b"),
        ("..", "part.pdf"),
        ("../..", "part.pdf"),
        ("", "part.pdf"),
        (" . ", "part.pdf"),
        ("a\nb\t\0c.pdf. .", "a b c.pdf"),
        ("invoice\u{202e}fdp.exe", "invoicefdp.exe"),
        ("a?b*c|d.txt", "a_b_c_d.txt"),
        (".profile", ".profile"),
    ] {
        assert_eq!(names::file(given, "application/pdf"), name, "{given:?}");
    }
    let long = names::file(&format!("{}.pdf", "ż".repeat(500)), "a/b");
    assert!(long.len() <= 200 && long.ends_with("ż.pdf"), "{long}");
    assert_eq!(names::message(None), "attached message.eml");
    assert_eq!(names::unnamed("image/png"), "picture.png");
    assert_eq!(names::unnamed("message/delivery-status"), "report.txt");
    assert_eq!(names::unnamed("strange"), "part.bin");
}

#[test]
fn equal_names_get_numbers() {
    let mut unique = UniqueNames::default();
    let given = ["a.txt", "A.txt", "a (2).txt", "a.txt", "b", "b"];
    assert_eq!(
        given.map(|name| unique.add(name)),
        [
            "a.txt",
            "A (2).txt",
            "a (2) (2).txt",
            "a (3).txt",
            "b",
            "b (2)"
        ]
    );
    // Many equal names take no quadratic time.
    for _ in 0..100_000 {
        unique.add("a.txt");
    }
}

#[test]
fn transfer_encodings_by_name() {
    assert_eq!(Transfer::named(" BASE64 "), Transfer::Base64);
    assert_eq!(Transfer::named("8bit"), Transfer::Raw);
}

/// Text that is made to look like parts of messages.
fn message_like() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        prop::sample::select(vec![
            &b"--b\n"[..],
            b"--b--\n",
            b"--c\r\n",
            b"--c--\r\n",
            b"\n",
            b"\r\n",
            b"\r",
            b"Content-Type: multipart/mixed; boundary=b\n",
            b"Content-Type: multipart/digest; boundary=\"c\"\r\n",
            b"Content-Type: message/rfc822\n",
            b"Content-Type: text/html; charset=shift_jis\n",
            b"Content-Type: text/plain; charset=utf-16\n",
            b"Content-Transfer-Encoding: base64\n",
            b"Content-Transfer-Encoding: quoted-printable\r\n",
            b"Content-Disposition: attachment; filename*0*=''%41; filename*1=x\n",
            b"Subject: =?utf-8?q?=C3?= =?utf-8?b?pA==?=\n",
            b"<meta charset=big5>",
            b"<!--",
            b"=3D",
            b"= \t",
            b"=",
            b"QUJD",
            b"\xc3",
            b"\xa4 ",
        ])
        .prop_map(<[u8]>::to_vec),
        prop::collection::vec(any::<u8>(), 0..12),
    ];
    prop::collection::vec(piece, 0..60).prop_map(|pieces| pieces.concat())
}

proptest! {
    /// Any message: no panic, every part lies in the message, none overlaps another,
    /// and it reads as many bytes as listed (`read` checks that).
    #[test]
    fn any_message_reads_as_listed(message in message_like()) {
        let found = scan(&message);
        let mut end = 0;
        for part in &found.list {
            prop_assert!(part.start >= end);
            end = part.start + part.len;
            prop_assert!(end <= message.len() as u64);
            let contents = read(&message, part);
            if part.kind != PartKind::File {
                prop_assert!(std::str::from_utf8(&contents).is_ok());
            }
            prop_assert!(!part.name.is_empty() && !part.name.contains(['/', '\\', '\0']));
        }
        let _ = header::as_text(&found.header, found.header_cut);
    }

    /// Names out of any text are one component and not too long.
    #[test]
    fn any_name_is_safe(given in any::<String>()) {
        for name in [names::file(&given, "a/b"), names::message(Some(&given)), names::with_eml(names::file(&given, "a/b"))] {
            prop_assert!(!name.is_empty() && name.len() <= 210, "{name:?}");
            prop_assert!(name != "." && name != "..");
            prop_assert!(!name.contains(['/', '\\', ':', '\0', '\n']), "{name:?}");
        }
        let _ = MessageName::of(&given);
        let _ = header::date(&given);
        let _ = header::readable(&given);
    }
}
