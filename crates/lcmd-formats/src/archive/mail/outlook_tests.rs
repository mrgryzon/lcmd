use std::io::{Cursor, Read, Seek, SeekFrom};

use proptest::prelude::*;

use super::compound::{self, Compound, File, SharedCopy};
use super::outlook::{self, Message};
use super::rtf::{Decompressor, RtfReader, Wraps};
use crate::vfs::CancelToken;

#[path = "../../../tests/support/outlook_builder.rs"]
pub(super) mod builder;

use builder::{DATE, Mapi, Node, compressed_rtf};

fn file(data: &[u8]) -> File {
    let reader: Box<dyn crate::vfs::ReadSeek + Send> = Box::new(Cursor::new(data.to_vec()));
    Compound::open(reader, &CancelToken::default()).unwrap()
}

fn holds_message(data: &[u8]) -> bool {
    compound::holds_message(Cursor::new(data), &CancelToken::default()).unwrap()
}

fn read(data: &[u8]) -> Message {
    Message::read(&mut file(data)).unwrap().expect("a message")
}

/// The names and contents of what is in a message.
fn items(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let message = read(data);
    message
        .items
        .iter()
        .map(|item| {
            let mut contents = Vec::new();
            outlook::open_whole(file(data), &item.content)
                .unwrap()
                .read_to_end(&mut contents)
                .unwrap();
            assert_eq!(contents.len() as u64, item.size, "{}", item.name);
            (item.name.clone(), contents)
        })
        .collect()
}

fn texts(data: &[u8]) -> Vec<(String, String)> {
    items(data)
        .into_iter()
        .map(|(name, contents)| (name, String::from_utf8(contents).unwrap()))
        .collect()
}

/// What is in the message besides its header.
fn check(message: Mapi, expected: &[(&str, &str)]) {
    let found = texts(&message.file());
    let found: Vec<(&str, &str)> = found[1..]
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    assert_eq!(found, expected);
}

fn header(message: Mapi) -> String {
    let (name, text) = texts(&message.file()).swap_remove(0);
    assert_eq!(name, "headers.txt");
    text
}

#[test]
fn everything_in_a_message() {
    for sector in [512, 4096] {
        let data = builder::compound(&builder::message().outer(), sector);
        assert!(holds_message(&data));
        let found = items(&data);
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "headers.txt",
                "message.txt",
                "message.html",
                "message.txt",
                "żółw.png",
                "large.bin",
                "Re_ inner.msg"
            ]
        );
        assert_eq!(
            String::from_utf8_lossy(&found[0].1),
            "From: Ann <ann@example.org>\nTo: Bob <bob@example.org>\nSubject: Grüße\n\
             Date: Tue, 14 Nov 2023 22:13:20 +0000\n"
        );
        assert_eq!(found[1].1, "Zażółć".as_bytes());
        assert_eq!(found[2].1, "<meta charset=utf-8>ü".as_bytes());
        assert_eq!(found[3].1, [0, 1, 255]);
        assert_eq!(found[4].1, builder::PICTURE);
        assert_eq!(found[5].1, builder::large());

        // The attached message is a file of its own, and so is one in it.
        let inner = items(&found[6].1);
        let names: Vec<&str> = inner.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["headers.txt", "message.txt", "deep.bin"]);
        assert_eq!(inner[1].1, b"A secret word");
        assert_eq!(inner[2].1, vec![7; 9000]);
        let inner = file(&found[6].1);
        assert!(
            inner.layout.has_stream(
                inner
                    .layout
                    .child(compound::ROOT, outlook::NAMES)
                    .unwrap()
                    .0,
                "__substg1.0_00020102"
            )
        );
    }
}

/// A file with more allocation sectors than its header names, also one made here.
#[test]
fn large_files() {
    let data: Vec<u8> = (0..2_500_000_u32).flat_map(u32::to_le_bytes).collect();
    let attachment = Mapi::default()
        .integer(0x3705, 1)
        .text(0x3707, "a.bin")
        .binary(0x3701, &data);
    let inner = Mapi::default().text(0x37, "in").attachment(attachment);
    let outer = Mapi::default().attachment(Mapi::default().object(inner.inner()));
    let found = items(&outer.file());
    assert_eq!(found[1].0, "in.msg");
    assert!(found[1].1.len() > 109 * 128 * 512);
    assert!(items(&found[1].1)[1].1 == data);
}

/// Storages with any number of entries, in a file made here: each is found again, and a
/// search as programs do it (by the sorted tree) finds it, too.
#[test]
fn a_storage_as_a_file_has_a_sorted_directory() {
    for count in 0..40_usize {
        let mut inner = Mapi::default().text(0x37, "x").inner();
        for number in 0..count {
            let name = format!("{}{number}", "n".repeat(number % 7 + 1));
            inner.push(Node::Stream(name, vec![1; number * 70]));
        }
        let expected = inner.len() + 1;
        let outer = Mapi::default().attachment(Mapi::default().object(inner));
        let made = items(&outer.file()).swap_remove(1).1;
        let file = file(&made);
        let layout = &file.layout;
        assert_eq!(layout.children(compound::ROOT).count(), expected);
        // The directory of a small file: each name is reached going left and right.
        let sector = |number: u32| (number as usize + 1) * 512;
        let directory = sector(compound::u32_at(&made, 48));
        let link =
            |entry: u32, at: usize| compound::u32_at(&made, directory + entry as usize * 128 + at);
        let is_red = |entry: u32| made[directory + entry as usize * 128 + 67] == 0;
        for (wanted, entry) in layout.children(compound::ROOT) {
            let key = compound::sort_key(&entry.name);
            let mut at = link(0, 76);
            assert!(!is_red(at));
            while at != wanted {
                let now = compound::sort_key(&layout.entry(at).unwrap().name);
                let next = link(at, if key < now { 68 } else { 72 });
                assert!(!is_red(at) || !is_red(next), "two red ones");
                at = next;
            }
        }
        // As many black entries on every way down.
        let mut ways = vec![(link(0, 76), 0)];
        let mut blacks = Vec::new();
        while let Some((entry, black)) = ways.pop() {
            if entry == u32::MAX {
                blacks.push(black);
                continue;
            }
            let black = black + i32::from(!is_red(entry));
            ways.extend([(link(entry, 68), black), (link(entry, 72), black)]);
        }
        blacks.dedup();
        assert_eq!(blacks.len(), 1, "{count}");
    }
}

#[test]
fn headers_that_were_kept() {
    let kept = "Microsoft Mail Internet Headers Version 2.0\r\nReceived: from a\r\n\tby b\r\n\
                Subject: =?utf-8?q?Gr=C3=BC=C3=9Fe?=\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\n\r\n";
    let data = Mapi::default().text(0x7D, kept).text(0x37, "other").file();
    assert_eq!(
        texts(&data)[0].1,
        "Received: from a by b\nSubject: Grüße\nDate: Tue, 14 Nov 2023 22:13:20 +0000\n"
    );
    let modified = read(&data).modified.unwrap();
    let since = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(since.as_secs(), DATE);
    // Longer than what is shown.
    let long = header(Mapi::default().text(0x7D, &"A: ż\r\n".repeat(60_000)));
    assert!(long.ends_with("…\n") && long.len() < 300_000);
}

#[test]
fn headers_that_are_made() {
    let recipient = |kind, name: &str, address: &str| {
        Mapi::default()
            .integer(0x0C15, kind)
            .text(0x3001, name)
            .text(0x3003, address)
    };
    let message = Mapi::default()
        // The prefix "Re: " as old programs mark it, and a line end.
        .text(0x37, "\u{1}\u{5}Re: a\r\nBcc: x\0")
        .text(0x0C1A, "Ann")
        .text(0x0C1F, "/O=COMPANY/CN=ANN")
        .text(0x1035, "<1@example.org>")
        .text(0x0E03, "Dan; Eve")
        .recipient(recipient(1, "Bob", "/O=COMPANY/CN=BOB"))
        .recipient(recipient(1, "c@example.org", "c@example.org"))
        .recipient(recipient(0x1000_0003, "", "d@example.org"));
    assert_eq!(
        header(message),
        "From: Ann\nTo: Bob, c@example.org\nCc: Dan; Eve\nBcc: d@example.org\n\
         Subject: Re: a  Bcc: x\nMessage-ID: <1@example.org>\n"
    );
    assert_eq!(header(Mapi::default()), "");
    // Hours of 1601 and of a year no calendar has.
    let mut odd = Mapi::default().text(0x37, "x");
    odd = odd.time(0x39, u64::MAX / 10_000_000 - 11_644_473_600);
    assert_eq!(header(odd), "Subject: x\n");
}

#[test]
fn texts_in_their_character_sets() {
    let text = |page, bytes: &[u8]| {
        Mapi::default()
            .integer(0x3FFD, page)
            .old_text(0x1000, bytes)
    };
    for (page, bytes, expected) in [
        (1251, &b"\xcf\xf0\xe8"[..], "При"),
        (932, b"\x93\xfa\x96\x7b", "日本"),
        (65_001, "żółć".as_bytes(), "żółć"),
        (852, b"\xa5", "ą"),
        (28_592, b"\xb1", "ą"),
        (20_127, b"gr\xfc\xdfe", "grüße"),
        (99_999, b"gr\xfc\xdfe", "grüße"),
        // A zero at the end is not of the text.
        (1252, b"a\r\nb\0", "a\r\nb"),
    ] {
        check(text(page, bytes), &[("message.txt", expected)]);
    }
    check(
        Mapi::default().text(0x1000, "a\u{1f600}ż\0"),
        &[("message.txt", "a\u{1f600}ż")],
    );
    // The page names its character set only where the message does not.
    let html = b"<meta charset=iso-8859-2>\xb1";
    check(
        Mapi::default().binary(0x1013, html),
        &[("message.html", "<meta charset=utf-8>ą")],
    );
    check(
        Mapi::default().integer(0x3FDE, 1252).binary(0x1013, html),
        &[("message.html", "<meta charset=utf-8>±")],
    );
    check(
        Mapi::default().text(0x1013, "<p>ż").text(0x1000, ""),
        &[("message.html", "\u{feff}<p>ż")],
    );
}

fn decompressed(data: &[u8]) -> Vec<u8> {
    let mut rtf = Vec::new();
    if let Some(mut reader) = Decompressor::new(data).unwrap() {
        reader.read_to_end(&mut rtf).unwrap();
    }
    rtf
}

/// The examples of MS-OXRTFCP, 3.1 and 3.2.
#[test]
fn compressed_rtf_of_the_specification() {
    let simple = b"\x2d\0\0\0\x2b\0\0\0LZFu\xf1\xc5\xc7\xa7\x03\0\x0a\0rcpg125\x42\
\x32\x0a\xf3 hel\x09\0 bw\x05\xb0ld}\x0a\x80\x0f\xa0";
    assert_eq!(
        String::from_utf8_lossy(&decompressed(simple)),
        "{\\rtf1\\ansi\\ansicpg1252\\pard hello world}\r\n"
    );
    let crossing = b"\x1a\0\0\0\x1c\0\0\0LZFu\xe2\xd4\x4b\x51\x41\0\x04 WXYZ\x0dn}\x01\x0e\xb0";
    assert_eq!(decompressed(crossing), b"{\\rtf1 WXYZWXYZWXYZWXYZWXYZ}");
    let stored = b"\x10\0\0\0\x04\0\0\0MELA\0\0\0\0{\\a}rest";
    assert_eq!(decompressed(stored), b"{\\a}");
    for broken in [&b""[..], b"LZFu", b"\x2d\0\0\0\x2b\0\0\0LZFX\0\0\0\0\0\0\0"] {
        assert_eq!(decompressed(broken), b"");
    }
    let long: Vec<u8> = (0..60_000_u32).map(|n| (n % 251) as u8).collect();
    assert_eq!(decompressed(&compressed_rtf(&long)), long);
}

fn unwrapped(rtf: &str, html: bool) -> String {
    let mut text = String::new();
    RtfReader::new(rtf.as_bytes(), html)
        .read_to_string(&mut text)
        .unwrap();
    text
}

const WRAPPED: &str = "{\\rtf1\\ansi\\ansicpg1251\\fromhtml1 \\deff0\r\n\
{\\fonttbl{\\f0\\fswiss\\fcharset204 Arial;}{\\f1\\fnil\\fcharset128 MS Gothic;}{\\f2\\fcharset2 Symbol;}}\r\n\
{\\colortbl\\red0\\green0\\blue0;}\r\n\\uc1\\pard\\plain\\deftab360 \\f0\\fs24 \r\n\
{\\*\\htmltag19 <html>}\r\n{\\*\\htmltag2 \\par }\r\n\
{\\*\\htmltag64 <p title=\"\\'cf\\{\\}\">}\\htmlrtf {\\htmlrtf0 \r\n\
\\'cf\\'f0\\'e8 {\\f1 \\'93\\'fa\\'96{}}{\\f1 \\'93\\'fa\\'96\\'7b}\\u261 ?\\u-10179 ?\\u-8704 ?\\ldblquote x\\rdblquote\\~y\r\n\
{\\*\\mhtmltag84 <a href=\"cid:x\">}{\\*\\htmltag84 &nbsp;}\\htmlrtf\\par}\\htmlrtf0 \r\n\
{\\*\\htmltag72 </p>}\\tab\\line z\\bin3 }}}{\\pict 00ff}\r\n{\\*\\htmltag27 </html>}}\r\n";

#[test]
fn a_web_page_in_rtf() {
    assert_eq!(Wraps::of(WRAPPED.as_bytes()), Wraps::Html);
    let page = unwrapped(WRAPPED, true);
    // The half character before a group is not one with what follows.
    assert_eq!(
        page,
        "<html>\r\n<p title=\"П{}\">При 日\u{fffd}日本ą😀“x”\u{a0}y&nbsp;</p>\t\r\nz</html>"
    );
    check(
        Mapi::default().binary(0x1009, &compressed_rtf(WRAPPED.as_bytes())),
        &[("message.html", &format!("\u{feff}{page}"))],
    );
    // A page that is there itself is taken.
    check(
        Mapi::default()
            .binary(0x1013, b"<p>")
            .binary(0x1009, &compressed_rtf(WRAPPED.as_bytes())),
        &[("message.html", "\u{feff}<p>")],
    );
}

#[test]
fn rtf_that_is_text() {
    let rtf = "{\\rtf1\\ansi\\ansicpg1250{\\fonttbl{\\f0 Arial;}}{\\info{\\title no}}{\\*\\generator no;}\
               \\pard Za\\'bf\\'f3\\'b3\\'e6 \\b bold\\b0\\par{\\field{\\*\\fldinst no}{\\fldrslt link}}\
               \\bullet\\emdash \\{a\\\\b\\}\\par a\\cell b\\cell\\row }";
    let text = "Zażółć bold\r\nlink•—{a\\b}\r\na\tb\t\r\n";
    assert_eq!(Wraps::of(rtf.as_bytes()), Wraps::Nothing);
    assert_eq!(unwrapped(rtf, false), text);
    let compressed = compressed_rtf(rtf.as_bytes());
    check(
        Mapi::default().binary(0x1009, &compressed),
        &[("message.txt", text), ("message.rtf", rtf)],
    );
    check(
        Mapi::default()
            .text(0x1000, "plain")
            .binary(0x1009, &compressed),
        &[("message.txt", "plain"), ("message.rtf", rtf)],
    );
    // Only a plain text in it.
    let rtf = "{\\rtf1\\ansi\\fromtext \\fonttbl;\\pard a\\par b}";
    assert_eq!(Wraps::of(rtf.as_bytes()), Wraps::Text);
    let rtf = "{\\rtf1\\ansi\\fromtext {\\fonttbl{\\f0 x;}}\\pard a\\par b}";
    let message = Mapi::default().binary(0x1009, &compressed_rtf(rtf.as_bytes()));
    check(message.clone(), &[("message.txt", "a\r\nb")]);
    check(message.text(0x1000, "a"), &[("message.txt", "a")]);
    // Nothing that can be read.
    check(Mapi::default().binary(0x1009, b"rubbish"), &[]);
}

#[test]
fn attachments_of_all_kinds() {
    let attachment = |method| Mapi::default().integer(0x3705, method);
    let object = vec![
        Node::Stream("CONTENTS".into(), b"object".to_vec()),
        Node::Storage(
            "inner".into(),
            vec![Node::Stream("a".into(), vec![1; 5000])],
        ),
    ];
    let data = Mapi::default()
        .attachment(attachment(1).text(0x3704, "SHORT.TXT").binary(0x3701, b"a"))
        .attachment(
            attachment(1)
                .text(0x3707, "C:\\dir\\..\\evil?.txt")
                .binary(0x3701, b"b"),
        )
        .attachment(attachment(1).text(0x370E, "IMAGE/PNG").binary(0x3701, b"c"))
        .attachment(attachment(1).text(0x3707, "empty.txt"))
        .attachment(
            attachment(7)
                .text(0x3707, "cloud.docx")
                .text(0x370D, "https://example.org/x"),
        )
        .attachment(attachment(6).text(0x3707, "sheet.ole").object(object))
        .attachment(
            attachment(5)
                .text(0x3001, "Named.MSG")
                .object(Mapi::default().text(0x37, "subject").inner()),
        )
        .attachment(attachment(5).object(Mapi::default().inner()))
        .file();
    let found = items(&data);
    let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "headers.txt",
            "SHORT.TXT",
            "evil_.txt",
            "picture.png",
            "empty.txt",
            "sheet.ole",
            "Named.MSG",
            "attached message.msg"
        ]
    );
    assert_eq!(
        read(&data).links,
        ["“cloud.docx” is not in this message, which has only a link to it: https://example.org/x"]
    );
    // An object is a compound file of its own, but no message.
    let mut object = file(&found[5].1);
    assert!(Message::read(&mut object).unwrap().is_none());
    let layout = object.layout.clone();
    let (index, _) = layout.child(compound::ROOT, "contents").unwrap();
    assert_eq!(object.contents(index, 100).unwrap(), b"object");
    let (inner, _) = layout.child(compound::ROOT, "inner").unwrap();
    assert_eq!(layout.child(inner, "a").unwrap().1.len, 5000);
}

#[test]
fn other_compound_files_are_no_messages() {
    let data = builder::compound(&[Node::Stream("WordDocument".into(), vec![0; 5000])], 512);
    assert!(!holds_message(&data));
    assert!(Message::read(&mut file(&data)).unwrap().is_none());
    // Only an attachment has properties.
    let data = builder::compound(&[Node::Storage("a".into(), Mapi::default().inner())], 512);
    assert!(Message::read(&mut file(&data)).unwrap().is_none());
    for other in [&b""[..], b"text", &compound::MAGIC, &[0; 5000]] {
        assert!(!holds_message(other));
    }
}

/// Counts the steps back and all steps of its reader.
struct Steps<'a> {
    inner: Cursor<&'a [u8]>,
    back: u32,
    all: u32,
}

impl Read for Steps<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buffer)
    }
}

impl Seek for Steps<'_> {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let before = self.inner.position();
        let after = self.inner.seek(from)?;
        self.back += u32::from(after < before);
        self.all += 1;
        Ok(after)
    }
}

/// `data` with the sectors of its directory in the opposite order.
fn with_the_directory_backwards(data: &[u8]) -> Vec<u8> {
    let number = |at: usize| compound::u32_at(data, at) as usize;
    let first = number(48);
    let next = |sector: usize| (number(76 + sector / 128 * 4) + 1) * 512 + sector % 128 * 4;
    let mut last = first;
    while number(next(last)) == last + 1 {
        last += 1;
    }
    let mut out = data.to_vec();
    let mut set = |at: usize, value: usize| {
        let value = u32::try_from(value).unwrap();
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    set(48, last);
    set(next(first), 0xFFFF_FFFE);
    for sector in first + 1..=last {
        set(next(sector), sector - 1);
    }
    for sector in first..=last {
        let to = (first + last - sector + 1) * 512;
        out[to..to + 512].copy_from_slice(&data[(sector + 1) * 512..(sector + 2) * 512]);
    }
    out
}

/// A step back is a decompression from the start in an archive, and a request on a
/// server.
#[test]
fn a_look_at_a_file_takes_few_steps_back() {
    let look = |data: &[u8]| {
        let mut steps = Steps {
            inner: Cursor::new(data),
            back: 0,
            all: 0,
        };
        let found = compound::holds_message(&mut steps, &CancelToken::default()).unwrap();
        (found, steps.back, steps.all)
    };
    let many: Vec<Node> = (0..6000)
        .map(|number| Node::Stream(format!("a{number}"), Vec::new()))
        .collect();
    let other = builder::compound(&many, 512);
    let (found, back, _) = look(&other);
    assert!(!found && back <= 4, "{back}");
    let message = builder::message().file();
    let (found, back, _) = look(&message);
    assert!(found && back <= 4, "{back}");
    let backwards = with_the_directory_backwards(&message);
    assert_eq!(items(&backwards), items(&message));
    assert!(look(&backwards).0);
    // Not looked at to its end: whether it is one is for the opening to say.
    let backwards = with_the_directory_backwards(&other);
    assert!(Message::read(&mut file(&backwards)).unwrap().is_none());
    let (found, back, all) = look(&backwards);
    assert!(found && back <= 17 && all < 100, "{back} of {all}");

    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(compound::holds_message(Cursor::new(&message), &cancel).is_err());
}

/// Attached messages share the names of properties: that must not multiply what a small
/// file holds.
#[test]
fn attached_messages_get_few_names_and_only_streams() {
    let size = |names: Vec<Node>| {
        let mut nodes = Mapi::default()
            .attachment(Mapi::default().object(Mapi::default().text(0x37, "x").inner()))
            .outer();
        nodes[0] = Node::Storage(super::outlook::NAMES.into(), names);
        let found = items(&builder::compound(&nodes, 512));
        let (name, data) = found.last().unwrap();
        assert_eq!(name, "x.msg");
        let layout = file(data).layout.clone();
        let names = layout.child(compound::ROOT, super::outlook::NAMES);
        (
            data.len(),
            names.map(|(index, _)| layout.children(index).count()),
        )
    };
    let streams = |count: usize| -> Vec<Node> {
        (0..count)
            .map(|number| Node::Stream(format!("__substg1.0_{number:08X}"), Vec::new()))
            .collect()
    };
    let (small, names) = size(streams(34));
    assert_eq!(names, Some(34));
    assert_eq!(size(streams(256)).1, Some(256));
    let (len, names) = size(streams(5000));
    assert!(len < small && names.is_none());
    // A storage there is not copied, nor what is in it.
    let mut nested = streams(34);
    nested.push(Node::Storage(
        "a".into(),
        vec![Node::Stream("b".into(), vec![1; 1 << 20])],
    ));
    assert_eq!(size(nested), (small, Some(34)));
}

/// Bytes at `at` of the file replaced by `value`.
fn patched(data: &[u8], at: usize, value: u32) -> Vec<u8> {
    let mut data = data.to_vec();
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    data
}

/// Where the directory entry called `name` is.
fn entry_of(data: &[u8], name: &str) -> usize {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    memchr::memmem::rfind(data, &name).unwrap()
}

#[test]
fn chains_and_trees_that_loop_end() {
    let data = builder::message().file();
    let whole = items(&data).len();
    // The entries before, after and in a storage, and the first in the directory.
    let entry = entry_of(&data, "__attach_version1.0_#00000000");
    for link in [68, 72, 76] {
        for target in [0, 1, 5, 9999, u32::MAX - 1] {
            let found = items(&patched(&data, entry + link, target));
            assert!(!found.is_empty() && found.len() <= whole);
        }
    }
    // A stream that says it is longer than the file, and one whose chain is a loop.
    let large = entry_of(&data, "__attach_version1.0_#00000002");
    let stream = memchr::memmem::find(&data[large + 128..], &{
        let name = "__substg1.0_37010102";
        name.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>()
    })
    .unwrap()
        + large
        + 128;
    let found = items(&patched(&data, stream + 120, 0xFFFF_FFF0));
    assert_eq!(
        found[5].1.len(),
        builder::large().len().next_multiple_of(512)
    );
    let start = compound::u32_at(&data, stream + 116);
    let table = compound::u32_at(&data, 76);
    let next = (table as usize + 1) * 512 + (start as usize + 3) * 4;
    let looped = patched(&patched(&data, next, start), stream + 120, 0x7FFF_FFFF);
    let found = items(&looped);
    let attachments: usize = found.iter().map(|(_, contents)| contents.len()).sum();
    assert!(attachments < 2 * data.len(), "{attachments}");
    // Cut: what is there is read.
    let cut = items(&patched(&data, next, 0xFFFF_FFFE));
    assert_eq!(cut[5].1, builder::large()[..4 * 512]);
}

#[test]
fn a_copy_has_everything_or_is_not_made() {
    let data = builder::large();
    let len = data.len() as u64;
    let copy = |max| SharedCopy::of(&mut data.as_slice(), max, &CancelToken::default()).unwrap();
    assert!(copy(len - 1).is_none());
    let mut copy = copy(len).unwrap();
    let mut read = Vec::new();
    copy.clone().read_to_end(&mut read).unwrap();
    assert_eq!(read, data);
    // Each has its own place.
    let mut end = [0; 4];
    copy.seek(SeekFrom::End(-4)).unwrap();
    copy.read_exact(&mut end).unwrap();
    assert_eq!(end, data[data.len() - 4..]);
    assert_eq!(copy.read(&mut end).unwrap(), 0);
}

#[test]
fn too_many_attachments_are_counted() {
    let mut message = Mapi::default();
    for number in 0..super::MAX_PARTS + 3 {
        let attachment = Mapi::default().text(0x3707, "a").binary(0x3701, b"x");
        message.nodes.push(Node::Storage(
            format!("__attach_version1.0_#{number:08X}"),
            attachment.inner(),
        ));
    }
    let message = read(&message.file());
    assert_eq!(message.items.len(), super::MAX_PARTS + 1);
    assert_eq!(message.omitted, 3);
}

/// Reads one byte at a time.
struct Slow<R>(R);

impl<R: Read> Read for Slow<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let len = buffer.len().min(1);
        self.0.read(&mut buffer[..len])
    }
}

proptest! {
    #[test]
    fn any_rtf_is_read(
        pieces in prop::collection::vec(prop::sample::select(vec![
            "{", "}", "\\*", "{\\*\\htmltag1 ", "\\htmlrtf ", "\\htmlrtf0 ", "\\u261 ", "\\u-10179?",
            "\\'", "\\'e", "\\'bf", "\\", "-", "7", "\\f1", "\\uc3 ", "\\bin2 ", "\\bin-5", "\r\n", "ż", "x",
            "{\\fonttbl", "\\fcharset128", "\\ansicpg932 ", "\\u99999999999", "\\par", "\\~", "\\plain",
        ]), 0..60),
        html in any::<bool>(),
    ) {
        let rtf = pieces.concat();
        let text = unwrapped(&rtf, html);
        let mut slow = String::new();
        RtfReader::new(Slow(rtf.as_bytes()), html).read_to_string(&mut slow).unwrap();
        prop_assert_eq!(text, slow);
    }

    #[test]
    fn any_compressed_rtf_is_read(data in prop::collection::vec(any::<u8>(), 0..400), known in any::<bool>()) {
        let mut data = data;
        if known && data.len() > 12 {
            data[8..12].copy_from_slice(b"LZFu");
            data[1] = 1;
        }
        prop_assert!(decompressed(&data).len() <= data.len() * 9);
    }
}

#[test]
fn the_start_of_a_damaged_file_is_no_message() {
    let data = builder::message().file();
    let mut found = 0;
    for len in (0..data.len()).step_by(97) {
        found += usize::from(holds_message(&data[..len]));
        let reader: Box<dyn crate::vfs::ReadSeek + Send> =
            Box::new(Cursor::new(data[..len].to_vec()));
        if let Ok(mut file) = Compound::open(reader, &CancelToken::default()) {
            let _ = Message::read(&mut file).unwrap();
        }
    }
    assert_eq!(found, 0, "the directory is at the end");
}
