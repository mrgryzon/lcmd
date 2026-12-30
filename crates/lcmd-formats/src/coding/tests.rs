#![allow(
    clippy::naive_bytecount,
    clippy::assert_is_empty,
    clippy::format_push_string
)]

use std::io::{self, BufReader, Cursor};

use proptest::prelude::*;

use super::*;

/// A decoded file as the sink saw it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Decoded {
    name: Option<String>,
    format: Option<Format>,
    data: Vec<u8>,
    damage: Vec<Damage>,
    finished: bool,
}

#[derive(Default)]
struct Collect {
    files: Vec<Decoded>,
    problems: Vec<Problem>,
    /// Names whose data is refused (`start` returns false).
    refuse: Vec<String>,
}

impl DecodeSink for Collect {
    fn start(&mut self, file: &FileStart) -> io::Result<bool> {
        if file
            .name
            .as_ref()
            .is_some_and(|name| self.refuse.contains(name))
        {
            return Ok(false);
        }
        self.files.push(Decoded {
            name: file.name.clone(),
            format: Some(file.format),
            ..Decoded::default()
        });
        Ok(true)
    }

    fn data(&mut self, bytes: &[u8]) -> io::Result<()> {
        let file = self.files.last_mut().expect("a file is open");
        assert!(!file.finished, "data after finish");
        file.data.extend_from_slice(bytes);
        Ok(())
    }

    fn finish(&mut self, damage: &[Damage]) -> io::Result<()> {
        let file = self.files.last_mut().expect("a file is open");
        assert!(!file.finished, "finished twice");
        file.finished = true;
        file.damage = damage.to_vec();
        Ok(())
    }

    fn problem(&mut self, problem: Problem) {
        self.problems.push(problem);
    }
}

fn run(input: &[u8]) -> (Collect, Result<DecodeSummary, DecodeError>) {
    let mut sink = Collect::default();
    // A small buffer, so lines cross buffer borders.
    let mut reader = BufReader::with_capacity(7, Cursor::new(input.to_vec()));
    let result = decode(&mut reader, &mut sink);
    (sink, result)
}

fn decoded(input: &[u8]) -> Collect {
    let (sink, result) = run(input);
    result.expect("decodes");
    sink
}

fn content(length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| u8::try_from((index * 7 + index / 251) % 256).unwrap())
        .collect()
}

/// Feeds `data` to an encoder in uneven chunks.
fn chunks(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let sizes = [1, 2, 3, 5, 44, 45, 46, 100, 4096];
    let mut rest = data;
    let mut index = 0;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let take = sizes[index % sizes.len()].min(rest.len());
        index += 1;
        let (now, later) = rest.split_at(take);
        rest = later;
        Some(now)
    })
}

fn base64_text(data: &[u8], line_length: Option<usize>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = Base64Encoder::new(line_length, b"\n");
    for chunk in chunks(data) {
        encoder.data(chunk, &mut out).unwrap();
    }
    encoder.finish(&mut out).unwrap();
    out
}

fn uu_text(data: &[u8], alphabet: UuAlphabet, name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = UuEncoder::new(alphabet);
    encoder.begin(name, &mut out).unwrap();
    for chunk in chunks(data) {
        encoder.data(chunk, &mut out).unwrap();
    }
    encoder.finish(&mut out).unwrap();
    out
}

/// yEnc text; with parts, each part as its own piece.
fn yenc_parts(data: &[u8], line: usize, part_size: Option<u64>) -> Vec<Vec<u8>> {
    struct Parts(Vec<Vec<u8>>);
    impl LineOut for Parts {
        fn line(&mut self, line: &[u8]) -> io::Result<()> {
            self.0.last_mut().unwrap().extend_from_slice(line);
            Ok(())
        }
        fn new_part(&mut self) -> io::Result<()> {
            self.0.push(Vec::new());
            Ok(())
        }
    }
    let mut out = Parts(vec![Vec::new()]);
    let spec = part_size.map(|part_size| YencPartSpec {
        part_size,
        file_size: data.len() as u64,
    });
    let mut encoder = YencEncoder::new("file.bin", data.len() as u64, line, spec);
    for chunk in chunks(data) {
        encoder.data(chunk, &mut out).unwrap();
    }
    encoder.finish(&mut out).unwrap();
    out.0
}

fn mime_text(files: &[(&str, &[u8])], line: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = MimeEncoder::new(line);
    encoder.begin(&mut out).unwrap();
    for (name, data) in files {
        encoder.begin_file(name, &mut out).unwrap();
        for chunk in chunks(data) {
            encoder.data(chunk, &mut out).unwrap();
        }
        encoder.end_file(&mut out).unwrap();
    }
    encoder.finish(&mut out).unwrap();
    out
}

fn one(sink: &Collect) -> &Decoded {
    assert_eq!(sink.files.len(), 1, "{:?}", sink.files);
    &sink.files[0]
}

// ----------------------------------------------------------------------------
// Base64

#[test]
fn base64_known_vectors() {
    for (data, text) in [
        (&b""[..], ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
    ] {
        let encoded = base64_text(data, Some(76));
        let expected = if text.is_empty() {
            String::new()
        } else {
            format!("{text}\n")
        };
        assert_eq!(String::from_utf8(encoded).unwrap(), expected);
    }
}

#[test]
fn base64_wrapped_and_unwrapped_round_trip() {
    let data = content(10_000);
    for line in [Some(4), Some(64), Some(76), Some(77), None] {
        let text = base64_text(&data, line);
        if let Some(length) = line {
            let width = (length / 4) * 4;
            assert!(
                text.split(|&byte| byte == b'\n')
                    .all(|line| line.len() <= width),
                "{line:?}"
            );
        } else {
            assert_eq!(text.iter().filter(|&&byte| byte == b'\n').count(), 1);
        }
        let sink = decoded(&text);
        let file = one(&sink);
        assert_eq!(file.name, None);
        assert_eq!(file.data, data, "{line:?}");
        assert!(file.damage.is_empty());
    }
}

#[test]
fn unwrapped_base64_longer_than_the_line_limit_decodes() {
    let data = content(MAX_LINE);
    let text = base64_text(&data, None);
    assert!(text.len() > MAX_LINE);
    assert_eq!(one(&decoded(&text)).data, data);
}

#[test]
fn base64_tolerates_crlf_url_safe_and_missing_padding() {
    let sink = decoded(b"Zm9v\r\nYmE\r\n");
    assert_eq!(one(&sink).data, b"fooba");
    let sink = decoded(b"-_-_");
    assert_eq!(one(&sink).data, [0xFB, 0xFF, 0xBF]);
}

#[test]
fn base64_reports_bad_characters_and_keeps_the_rest() {
    let sink = decoded(b"Zm9v\nYm*Fy\n");
    // `*` is not Base64, so the text is not plain Base64: no file.
    assert!(sink.files.is_empty());
    let mut decoder = Base64Decoder::new();
    let mut out = Vec::new();
    decoder.feed(b"Zm9v Ym*Fy", &mut out);
    let damage = decoder.finish(&mut out);
    assert_eq!(out, b"foobar");
    assert_eq!(damage, vec![Damage::BadCharacters(1)]);
}

#[test]
fn begin_base64_blocks() {
    let mut text = b"some text first\nbegin-base64 644 a b.txt\n".to_vec();
    text.extend(base64_text(b"hello world", Some(76)));
    text.extend_from_slice(b"====\ntrailing text\n");
    let sink = decoded(&text);
    let file = one(&sink);
    assert_eq!(file.name.as_deref(), Some("a b.txt"));
    assert_eq!(file.data, b"hello world");
    assert!(file.damage.is_empty());
    assert_eq!(file.format, Some(Format::Base64));
}

#[test]
fn begin_base64_without_end_is_damaged() {
    let mut text = b"begin-base64 644 x\n".to_vec();
    text.extend(base64_text(b"hello", Some(76)));
    let sink = decoded(&text);
    assert_eq!(one(&sink).data, b"hello");
    assert_eq!(one(&sink).damage, vec![Damage::MissingEnd]);
}

// ----------------------------------------------------------------------------
// UUE and XXE

#[test]
fn uue_known_vector() {
    let sink = decoded(b"begin 644 cat.txt\n#0V%T\n`\nend\n");
    let file = one(&sink);
    assert_eq!(file.name.as_deref(), Some("cat.txt"));
    assert_eq!(file.data, b"Cat");
    assert!(file.damage.is_empty());
    assert_eq!(
        uu_text(b"Cat", UuAlphabet::Uu, "cat.txt"),
        b"begin 644 cat.txt\n#0V%T\n`\nend\n"
    );
}

#[test]
fn uue_and_xxe_round_trip() {
    for alphabet in [UuAlphabet::Uu, UuAlphabet::Xx] {
        for length in [0, 1, 2, 3, 44, 45, 46, 90, 1000] {
            let data = content(length);
            let text = uu_text(&data, alphabet, "data.bin");
            let sink = decoded(&text);
            let file = one(&sink);
            assert_eq!(file.data, data, "{alphabet:?} {length}");
            assert!(
                file.damage.is_empty(),
                "{alphabet:?} {length}: {:?}",
                file.damage
            );
        }
    }
}

#[test]
fn uue_lines_with_stripped_trailing_spaces_decode() {
    // Two zero bytes encode as spaces when not written as backquotes.
    let sink = decoded(b"begin 644 z\n\"    \n`\nend\n");
    assert_eq!(one(&sink).data, [0, 0]);
    let sink = decoded(b"begin 644 z\n\"\n`\nend\n");
    assert_eq!(one(&sink).data, [0, 0]);
}

#[test]
fn xxe_is_recognised_by_its_alphabet() {
    let text = uu_text(b"Hello, xxencode!", UuAlphabet::Xx, "x");
    let first = text.split(|&byte| byte == b'\n').nth(1).unwrap();
    assert_eq!(UuAlphabet::guess(first), UuAlphabet::Xx);
    let text = uu_text(b"Hello, uuencode!", UuAlphabet::Uu, "x");
    let first = text.split(|&byte| byte == b'\n').nth(1).unwrap();
    assert_eq!(UuAlphabet::guess(first), UuAlphabet::Uu);
}

#[test]
fn uue_without_end_and_several_files() {
    let mut text = uu_text(b"first", UuAlphabet::Uu, "one");
    text.extend(b"between the files\n");
    text.extend(uu_text(b"second", UuAlphabet::Xx, "two"));
    let truncated = uu_text(b"third file", UuAlphabet::Uu, "three");
    // Without the zero-length line and `end`.
    let cut = truncated.len() - 6;
    text.extend_from_slice(&truncated[..cut]);
    let sink = decoded(&text);
    assert_eq!(sink.files.len(), 3);
    assert_eq!(sink.files[0].data, b"first");
    assert_eq!(sink.files[1].data, b"second");
    assert_eq!(sink.files[2].data, b"third file");
    assert_eq!(sink.files[2].damage, vec![Damage::MissingEnd]);
}

#[test]
fn uue_bad_characters_are_counted() {
    let sink = decoded(b"begin 644 z\n#0V\x7fT\n`\nend\n");
    assert_eq!(one(&sink).damage, vec![Damage::BadCharacters(1)]);
}

#[test]
fn begin_lines_need_a_mode_and_a_name() {
    for line in [
        &b"begin 644\n"[..],
        b"begin x44 name\n",
        b"begin  name\n",
        b"beginning of text\n",
    ] {
        let mut text = line.to_vec();
        text.extend_from_slice(b"#0V%T\n`\nend\n");
        assert!(decoded(&text).files.is_empty(), "{line:?}");
    }
}

// ----------------------------------------------------------------------------
// yEnc

#[test]
fn yenc_round_trip_single_and_multipart() {
    for length in [0, 1, 100, 1000, 5000] {
        let data = content(length);
        for line in [16, 128, 300] {
            let parts = yenc_parts(&data, line, None);
            assert_eq!(parts.len(), 1);
            let sink = decoded(&parts[0]);
            let file = one(&sink);
            assert_eq!(file.data, data, "{length} {line}");
            assert!(file.damage.is_empty(), "{:?}", file.damage);
            for part_size in [1, 7, 999, 1000, 4096] {
                let parts = yenc_parts(&data, line, Some(part_size));
                let total = (length as u64).div_ceil(part_size).max(1);
                assert_eq!(parts.len() as u64, total, "{length} {part_size}");
                let joined = parts.concat();
                let sink = decoded(&joined);
                let file = one(&sink);
                assert_eq!(file.data, data, "{length} {line} {part_size}");
                assert!(file.damage.is_empty(), "{:?}", file.damage);
                assert_eq!(file.name.as_deref(), Some("file.bin"));
            }
        }
    }
}

#[test]
fn yenc_escapes_critical_characters() {
    // Bytes that encode to NUL, LF, CR, `=`, tab, space and dot.
    let data: Vec<u8> = [214, 224, 227, 19, 223, 246, 4]
        .iter()
        .copied()
        .cycle()
        .take(700)
        .collect();
    let parts = yenc_parts(&data, 128, None);
    for line in parts[0].split(|&byte| byte == b'\n') {
        assert!(!line.contains(&0) && !line.contains(&b'\r'));
        assert!(!line.starts_with(b".") && !line.starts_with(b" ") && !line.starts_with(b"\t"));
        assert!(!line.ends_with(b" ") && !line.ends_with(b"\t"));
    }
    assert_eq!(one(&decoded(&parts[0])).data, data);
}

#[test]
fn yenc_crc_mismatch_is_reported_and_the_data_kept() {
    let data = content(500);
    let mut text = yenc_parts(&data, 128, None).remove(0);
    // Change one data byte of the first data line.
    let second = text.iter().position(|&byte| byte == b'\n').unwrap() + 3;
    text[second] = if text[second] == b'a' { b'b' } else { b'a' };
    let sink = decoded(&text);
    let file = one(&sink);
    assert_eq!(file.data.len(), 500);
    assert!(
        file.damage
            .iter()
            .any(|damage| matches!(damage, Damage::CrcMismatch { .. })),
        "{:?}",
        file.damage
    );
}

#[test]
fn yenc_missing_part_keeps_the_parts_before_it() {
    let data = content(3000);
    let parts = yenc_parts(&data, 128, Some(1000));
    assert_eq!(parts.len(), 3);
    let joined = [parts[0].clone(), parts[2].clone()].concat();
    let sink = decoded(&joined);
    let file = one(&sink);
    assert_eq!(file.data, &data[..1000]);
    assert!(file.damage.contains(&Damage::MissingPart {
        expected: 2,
        found: 3
    }));
    assert_eq!(
        sink.problems,
        vec![Problem::OrphanPart {
            name: "file.bin".to_owned(),
            part: 3
        }]
    );
}

#[test]
fn yenc_parts_out_of_order_or_last_missing() {
    let data = content(3000);
    let parts = yenc_parts(&data, 128, Some(1000));
    let swapped = [parts[1].clone(), parts[0].clone(), parts[2].clone()].concat();
    let sink = decoded(&swapped);
    // Part 2 first is an orphan; part 1 starts the file and part 3 follows
    // without part 2.
    assert_eq!(sink.files.len(), 1);
    assert_eq!(sink.files[0].data, &data[..1000]);
    assert!(!sink.files[0].damage.is_empty());
    let first_two = [parts[0].clone(), parts[1].clone()].concat();
    let sink = decoded(&first_two);
    assert_eq!(one(&sink).data, &data[..2000]);
    assert_eq!(one(&sink).damage, vec![Damage::MissingEnd]);
}

#[test]
fn yenc_huge_declared_sizes_are_not_trusted() {
    let text = b"=ybegin line=128 size=18446744073709551615 name=big\nabc\n=yend size=18446744073709551615\n";
    let sink = decoded(text);
    let file = one(&sink);
    assert_eq!(file.data.len(), 3);
    assert!(file.damage.contains(&Damage::SizeMismatch {
        expected: u64::MAX,
        actual: 3
    }));
    let text = b"=ybegin part=1 total=18446744073709551615 line=128 size=99999999999 name=big\n=ypart begin=1 end=99999999999\nabc\n=yend size=3 part=1\n";
    let sink = decoded(text);
    assert_eq!(one(&sink).data.len(), 3);
    assert_eq!(one(&sink).damage, vec![Damage::MissingEnd]);
}

#[test]
fn yenc_names_with_spaces_and_hostile_names_are_passed_on() {
    let sink = decoded(b"=ybegin line=128 size=0 name=  my file.txt \n=yend size=0\n");
    assert_eq!(one(&sink).name.as_deref(), Some("my file.txt"));
    let sink = decoded(b"=ybegin line=128 size=0 name=../../etc/passwd\n=yend size=0\n");
    assert_eq!(one(&sink).name.as_deref(), Some("../../etc/passwd"));
}

// ----------------------------------------------------------------------------
// MIME

#[test]
fn mime_round_trip_with_two_files() {
    let first = content(5000);
    let second = b"second file".to_vec();
    let long_name = format!("{}€ ünïcödé.txt", "x".repeat(100));
    let text = mime_text(&[("a.bin", &first), (&long_name, &second)], 76);
    assert!(
        text.split(|&byte| byte == b'\n')
            .all(|line| line.len() <= 78)
    );
    let sink = decoded(&text);
    assert_eq!(sink.files.len(), 2);
    assert_eq!(sink.files[0].name.as_deref(), Some("a.bin"));
    assert_eq!(sink.files[0].data, first);
    assert_eq!(sink.files[1].name.as_deref(), Some(long_name.as_str()));
    assert_eq!(sink.files[1].data, second);
    assert!(sink.files.iter().all(|file| file.damage.is_empty()));
    assert!(sink.problems.is_empty());
}

const EML: &str = "From sender@example.com Mon Jan  1 00:00:00 2026\r
From: Sender <sender@example.com>\r
Subject: Two attachments\r
MIME-Version: 1.0\r
Content-Type: multipart/mixed;\r
 boundary=\"outer\"\r
\r
Preamble.\r
--outer\r
Content-Type: multipart/alternative; boundary=inner\r
\r
--inner\r
Content-Type: text/plain\r
\r
The body, not a file.\r
--inner\r
Content-Type: text/html\r
Content-Transfer-Encoding: quoted-printable\r
Content-Disposition: inline; filename=\"=?UTF-8?Q?caf=C3=A9?= =?UTF-8?B?Lmh0bWw=?=\"\r
\r
<p>caf=C3=A9 au lait, a long line that is wrapped =\r
softly</p>\r
<p>second</p>\r
--inner--\r
--outer\r
Content-Type: application/octet-stream;\r
\tname*0*=UTF-8''%E2%82%AC%20report;\r
\tname*1=\" final.pdf\"\r
Content-Transfer-Encoding: base64\r
Content-Disposition: attachment\r
\r
aGVsbG8g\r
d29ybGQ=\r
--outer\r
Content-Type: text/plain; name=notes.txt\r
Content-Transfer-Encoding: 7bit\r
\r
line one\r
line two\r
--outer--\r
Epilogue.\r
";

#[test]
fn mime_message_with_nesting_encoded_names_and_encodings() {
    let sink = decoded(EML.as_bytes());
    let names: Vec<_> = sink
        .files
        .iter()
        .map(|file| file.name.clone().unwrap())
        .collect();
    assert_eq!(names, ["café.html", "€ report final.pdf", "notes.txt"]);
    assert_eq!(
        String::from_utf8(sink.files[0].data.clone()).unwrap(),
        "<p>café au lait, a long line that is wrapped softly</p>\r\n<p>second</p>"
    );
    assert_eq!(sink.files[1].data, b"hello world");
    assert_eq!(sink.files[2].data, b"line one\r\nline two");
    assert!(sink.files.iter().all(|file| file.damage.is_empty()));
    assert!(sink.problems.is_empty());
}

#[test]
fn mime_without_closing_boundary() {
    let cut = EML.find("--outer--").unwrap();
    let sink = decoded(&EML.as_bytes()[..cut]);
    assert_eq!(sink.files.len(), 3);
    assert_eq!(sink.files[2].damage, vec![Damage::MissingEnd]);
}

#[test]
fn mime_attached_message_is_looked_into() {
    let text = "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=a\r\n\r\n--a\r\nContent-Type: message/rfc822\r\n\r\nSubject: inner\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain; name=\"in.txt\"\r\n\r\ninside\r\n--b--\r\n--a--\r\n";
    let sink = decoded(text.as_bytes());
    assert_eq!(one(&sink).name.as_deref(), Some("in.txt"));
    assert_eq!(one(&sink).data, b"inside");
}

fn nested(depth: usize) -> String {
    let mut text = String::from("MIME-Version: 1.0\r\n");
    for level in 0..depth {
        text.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=b{level}\r\n\r\n--b{level}\r\n"
        ));
    }
    text.push_str("Content-Type: text/plain; name=deep.txt\r\n\r\ndeep\r\n");
    for level in (0..depth).rev() {
        text.push_str(&format!("--b{level}--\r\n"));
    }
    text
}

#[test]
fn mime_nesting_deeper_than_the_cap_is_skipped() {
    let sink = decoded(nested(MAX_MIME_DEPTH + 10).as_bytes());
    assert!(sink.files.is_empty(), "{:?}", sink.files);
    assert_eq!(sink.problems, vec![Problem::TooDeep]);
    let sink = decoded(nested(MAX_MIME_DEPTH).as_bytes());
    assert_eq!(one(&sink).data, b"deep");
    assert!(sink.problems.is_empty());
}

#[test]
fn mime_many_parts_stop_at_the_file_cap() {
    let mut text =
        String::from("MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n");
    for index in 0..MAX_FILES + 5 {
        text.push_str(&format!(
            "--x\r\nContent-Type: text/plain; name=f{index}\r\n\r\n{index}\r\n"
        ));
    }
    text.push_str("--x--\r\n");
    let (sink, result) = run(text.as_bytes());
    let summary = result.unwrap();
    assert_eq!(summary.files, MAX_FILES);
    assert_eq!(sink.files.len(), MAX_FILES);
    assert_eq!(sink.problems, vec![Problem::TooManyFiles]);
}

#[test]
fn mime_unknown_transfer_encoding_keeps_the_data() {
    let text = "MIME-Version: 1.0\r\nContent-Type: application/x; name=a\r\nContent-Transfer-Encoding: x-weird\r\n\r\nraw\r\n";
    let sink = decoded(text.as_bytes());
    assert_eq!(one(&sink).data, b"raw");
    assert_eq!(
        one(&sink).damage,
        vec![Damage::UnknownEncoding("x-weird".to_owned())]
    );
}

#[test]
fn mime_huge_header_is_cut() {
    let mut text = String::from("MIME-Version: 1.0\r\nX-Junk: a\r\n");
    for _ in 0..(MAX_HEADER_BYTES / 10) {
        text.push_str(" continued\r\n");
    }
    text.push_str("Content-Type: text/plain; name=late.txt\r\n\r\nbody\r\n");
    // The content type came after the cap: no file, no panic.
    assert!(decoded(text.as_bytes()).files.is_empty());
}

#[test]
fn header_words_and_parameters() {
    assert_eq!(decode_header_words("=?ISO-8859-1?Q?a=E9b?="), "aéb");
    assert_eq!(
        decode_header_words("=?utf-8?b?w6k=?= =?utf-8?b?w6k=?="),
        "éé"
    );
    assert_eq!(decode_header_words("plain =?x?q?y?= text"), "plain y text");
    assert_eq!(
        decode_header_words("broken =?utf-8?q?"),
        "broken =?utf-8?q?"
    );
    // A character split between two words, as some programs write it.
    assert_eq!(
        decode_header_words("=?utf-8?b?w6nD?= =?utf-8?b?qQ==?= b"),
        "éé b"
    );
    // Time in proportion to the text, whatever is in it.
    for text in ["=?", "=?a?q? ", "=?utf-8?q?a?= ", "=?a?b?"] {
        assert!(decode_header_words(&text.repeat(200_000)).len() >= 200_000);
    }
    let (main, parameters) =
        parse_parameters("Attachment; FileName*=iso-8859-1'en'%E9t%E9.txt; size=3");
    assert_eq!(main, "attachment");
    assert_eq!(
        parameters,
        vec![
            ("size".to_owned(), "3".to_owned()),
            ("filename".to_owned(), "été.txt".to_owned())
        ]
    );
    let (_, parameters) = parse_parameters("a; name=\"semi;colon \\\"q\\\"\"");
    assert_eq!(
        parameters,
        vec![("name".to_owned(), "semi;colon \"q\"".to_owned())]
    );
    // A gap in the sections: the rest is ignored.
    let (_, parameters) = parse_parameters("a; n*0=one; n*2=three");
    assert_eq!(parameters, vec![("n".to_owned(), "one".to_owned())]);
}

#[test]
fn detection() {
    assert_eq!(
        detect(b"Subject: x\nMIME-Version: 1.0\n\nbody", true),
        Layout::Mime
    );
    assert_eq!(
        detect(b"From: x\nSubject: y\n\nbegin 644 a\n", true),
        Layout::Blocks
    );
    assert_eq!(detect(b"QUJD\nREVG\n", true), Layout::Base64);
    assert_eq!(detect(b"hello world\n", true), Layout::Blocks);
    assert_eq!(detect(b"", true), Layout::Blocks);
    assert_eq!(
        detect(b"text\n=ybegin line=1 size=1 name=a\n", true),
        Layout::Blocks
    );
}

// ----------------------------------------------------------------------------
// Hostile and broken input

#[test]
fn a_line_without_end_is_an_error_after_the_cap_and_earlier_files_stay() {
    let mut text = uu_text(b"good", UuAlphabet::Uu, "good.txt");
    text.extend_from_slice(b"begin 644 bad.txt\n");
    text.extend(std::iter::repeat_n(b'M', MAX_LINE + 10));
    let (sink, result) = run(&text);
    assert!(matches!(result, Err(DecodeError::LineTooLong)));
    assert_eq!(sink.files.len(), 2);
    assert_eq!(sink.files[0].data, b"good");
    assert!(sink.files[0].damage.is_empty());
    assert_eq!(sink.files[1].damage, vec![Damage::Incomplete]);
}

#[test]
fn a_line_of_exactly_the_cap_is_read() {
    let mut input = Cursor::new(vec![b'a'; 10]);
    let mut lines = LineReader::with_limit(&mut input, 10);
    assert_eq!(lines.next_line().unwrap().unwrap().bytes.len(), 10);
    let mut input = Cursor::new(vec![b'a'; 11]);
    let mut lines = LineReader::with_limit(&mut input, 10);
    assert!(matches!(lines.next_line(), Err(lines::LineError::TooLong)));
    let mut input = Cursor::new(b"0123456789\r\nx".to_vec());
    let mut lines = LineReader::with_limit(&mut input, 10);
    let line = lines.next_line().unwrap().unwrap();
    assert_eq!(
        (line.bytes.as_slice(), line.ending),
        (&b"0123456789"[..], &b"\r\n"[..])
    );
    assert_eq!(lines.next_line().unwrap().unwrap().ending, b"");
    assert!(lines.next_line().unwrap().is_none());
}

#[test]
fn a_refused_file_is_skipped_and_the_next_one_decoded() {
    let mut text = uu_text(b"first", UuAlphabet::Uu, "skip.me");
    text.extend(yenc_parts(b"second", 128, None).concat());
    let mut sink = Collect {
        refuse: vec!["skip.me".to_owned()],
        ..Collect::default()
    };
    let mut reader = Cursor::new(text);
    let summary = decode(&mut reader, &mut sink).unwrap();
    assert_eq!(summary.files, 2);
    assert_eq!(sink.files.len(), 1);
    assert_eq!(sink.files[0].data, b"second");
}

#[test]
fn sink_errors_stop_the_decoding() {
    struct Failing;
    impl DecodeSink for Failing {
        fn start(&mut self, _: &FileStart) -> io::Result<bool> {
            Ok(true)
        }
        fn data(&mut self, _: &[u8]) -> io::Result<()> {
            Err(io::Error::other("disk full"))
        }
        fn finish(&mut self, _: &[Damage]) -> io::Result<()> {
            panic!("finish after a sink error");
        }
        fn problem(&mut self, _: Problem) {}
    }
    let text = uu_text(b"data", UuAlphabet::Uu, "a");
    let error = decode(&mut Cursor::new(text), &mut Failing).unwrap_err();
    assert!(matches!(error, DecodeError::Io(_)));
}

fn check_finished(sink: &Collect) {
    assert!(
        sink.files.iter().all(|file| file.finished),
        "{:?}",
        sink.files
    );
}

fn line_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("begin 644 a".to_owned()),
        Just("begin-base64 644 b".to_owned()),
        Just("end".to_owned()),
        Just("====".to_owned()),
        Just("`".to_owned()),
        Just("=ybegin part=1 total=3 line=128 size=10 name=y".to_owned()),
        Just("=ybegin part=2 total=3 line=128 size=10 name=y".to_owned()),
        Just("=ypart begin=1 end=5".to_owned()),
        Just("=yend size=5 part=1 pcrc32=12345678 crc32=1".to_owned()),
        Just("MIME-Version: 1.0".to_owned()),
        Just("Content-Type: multipart/mixed; boundary=q".to_owned()),
        Just("Content-Type: message/rfc822".to_owned()),
        Just("Content-Type: text/plain; name*0*=utf-8''%FF%; name*1=x".to_owned()),
        Just("Content-Transfer-Encoding: quoted-printable".to_owned()),
        Just("Content-Transfer-Encoding: base64".to_owned()),
        Just("--q".to_owned()),
        Just("--q--".to_owned()),
        Just(String::new()),
        "[ -~]{0,80}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn base64_round_trips(
        data in proptest::collection::vec(any::<u8>(), 1..3000),
        line in proptest::option::of(4_usize..200),
    ) {
        let sink = decoded(&base64_text(&data, line));
        prop_assert_eq!(&one(&sink).data, &data);
    }

    #[test]
    fn uu_round_trips(data in proptest::collection::vec(any::<u8>(), 0..3000), xx in any::<bool>()) {
        let alphabet = if xx { UuAlphabet::Xx } else { UuAlphabet::Uu };
        let sink = decoded(&uu_text(&data, alphabet, "n"));
        prop_assert_eq!(&one(&sink).data, &data);
        prop_assert!(one(&sink).damage.is_empty());
    }

    #[test]
    fn yenc_round_trips(
        data in proptest::collection::vec(any::<u8>(), 0..3000),
        line in 16_usize..300,
        part in proptest::option::of(1_u64..2000),
    ) {
        let joined = yenc_parts(&data, line, part).concat();
        let sink = decoded(&joined);
        prop_assert_eq!(&one(&sink).data, &data);
        prop_assert!(one(&sink).damage.is_empty(), "{:?}", one(&sink).damage);
    }

    #[test]
    fn mime_round_trips(
        files in proptest::collection::vec(
            ("[^\\x00-\\x1f]{1,80}", proptest::collection::vec(any::<u8>(), 0..2000)),
            1..4,
        ),
        line in 4_usize..100,
    ) {
        let named: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice()))
            .collect();
        let sink = decoded(&mime_text(&named, line));
        prop_assert_eq!(sink.files.len(), files.iter().filter(|(name, _)| !name.trim().is_empty()).count());
        let kept = files.iter().filter(|(name, _)| !name.trim().is_empty());
        for (file, (name, data)) in sink.files.iter().zip(kept) {
            prop_assert_eq!(file.name.as_deref(), Some(name.trim()));
            prop_assert_eq!(&file.data, data);
        }
    }

    #[test]
    fn random_bytes_never_panic(data in proptest::collection::vec(any::<u8>(), 0..4000)) {
        let (sink, _) = run(&data);
        check_finished(&sink);
    }

    #[test]
    fn random_text_with_markers_never_panics(lines in proptest::collection::vec(line_strategy(), 0..60)) {
        let text = lines.join("\n");
        let (sink, _) = run(text.as_bytes());
        check_finished(&sink);
        let (sink, _) = run(format!("MIME-Version: 1.0\n{text}").as_bytes());
        check_finished(&sink);
    }

    #[test]
    fn truncated_encodings_never_panic(
        data in proptest::collection::vec(any::<u8>(), 0..2000),
        cut in any::<prop::sample::Index>(),
    ) {
        // How much longer than the data a decoded file may get: a last line
        // cut short is taken for a Base64 group, for a whole line of up to 63
        // bytes (its count alone does not tell XXE from UUE, and missing
        // characters are zeros), or for yEnc data (`=ypar`).
        for (text, slack) in [
            (base64_text(&data, Some(76)), Some(3)),
            (uu_text(&data, UuAlphabet::Uu, "a"), Some(63)),
            (uu_text(&data, UuAlphabet::Xx, "a"), Some(63)),
            (yenc_parts(&data, 128, Some(500)).concat(), Some(5)),
            // A header cut short can leave the body undecoded (copied as it is).
            (mime_text(&[("a", &data)], 76), None),
        ] {
            let end = cut.index(text.len() + 1);
            let (sink, _) = run(&text[..end]);
            check_finished(&sink);
            for file in &sink.files {
                prop_assert!(slack.is_none_or(|slack| file.data.len() <= data.len() + slack));
            }
        }
    }
}
