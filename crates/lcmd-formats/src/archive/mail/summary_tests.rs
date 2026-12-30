use std::io::{self, Cursor, Read, Seek, SeekFrom, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::summary::{HEADER_LIMIT, MAX_FIELD, MessageFields, may_be_message, message_fields};
use crate::vfs::CancelToken;

use super::outlook_tests::builder::{self, DATE, Mapi};

/// A file that counts the bytes read of it.
struct Counted(Cursor<Vec<u8>>, Arc<AtomicU64>);

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.0.read(buffer)?;
        self.1.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

impl Seek for Counted {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.seek(position)
    }
}

fn counted(name: &str, folder: Option<&str>, data: &[u8]) -> (Option<MessageFields>, u64) {
    let read = Arc::new(AtomicU64::new(0));
    let reader = Box::new(Counted(Cursor::new(data.to_vec()), Arc::clone(&read)));
    let found = message_fields(name, folder, reader, &CancelToken::default()).unwrap();
    (found, read.load(Ordering::Relaxed))
}

fn fields(name: &str, data: &[u8]) -> Option<MessageFields> {
    counted(name, Some("cur"), data).0
}

fn of(data: &[u8]) -> MessageFields {
    fields("a.eml", data).expect("a message")
}

fn expect(sender: &str, subject: &str, date: Option<u64>) -> MessageFields {
    let text = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    MessageFields {
        sender: text(sender),
        subject: text(subject),
        date: date.map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
    }
}

const PLAIN: &[u8] = b"From: =?utf-8?q?J=C3=B3zef_K?= <jozef@example.org>\r\n\
Subject: =?iso-8859-2?b?v/PzdA==?=\r\n =?utf-8?q?_and_more?=\r\n\
Date: Tue, 14 Nov 2023 23:13:20 +0100\r\n\
\r\n\
From: not this one\r\n\
Subject: nor this\r\n";

#[test]
fn encoded_words_and_folded_headers() {
    assert_eq!(of(PLAIN), expect("Józef K", "żóót and more", Some(DATE)));
}

#[test]
fn senders() {
    let sender = |from: &str| of(format!("From: {from}\n\n").as_bytes()).sender;
    for (from, expected) in [
        ("ann@example.org", "ann@example.org"),
        ("<ann@example.org>", "ann@example.org"),
        ("Ann Lee <ann@example.org>", "Ann Lee"),
        (r#""Lee, \"A\" <x>" <ann@example.org>"#, r#"Lee, "A" <x>"#),
        ("ann@example.org (Ann Lee)", "Ann Lee"),
        ("Ann <ann@example.org>, Bob <bob@example.org>", "Ann"),
        ("\"\" <ann@example.org>", "ann@example.org"),
    ] {
        assert_eq!(sender(from).as_deref(), Some(expected), "{from}");
    }
    assert_eq!(sender(""), None);
}

#[test]
fn eight_bit_headers_and_missing_fields() {
    // Latin-1 without saying so.
    let found = of(b"From: M\xfcller <m@example.org>\nSubject: Gr\xfc\xdfe\n\nx");
    assert_eq!(found, expect("Müller", "Grüße", None));
    assert_eq!(of(b"To: a@b\nDate: yesterday\n\n"), expect("", "", None));
}

#[test]
fn values_are_one_short_line_without_direction_characters() {
    let found = of(format!(
        "From: \u{202e}gpj.exe\u{2069} <a@b>\nSubject: =?utf-8?q?a=0Ab=1Bc?=\u{2028}d {}\n\n",
        "x".repeat(1000)
    )
    .as_bytes());
    assert_eq!(found.sender.as_deref(), Some("gpj.exe"));
    let subject = found.subject.unwrap();
    assert!(subject.starts_with("a b c d x"), "{subject:?}");
    assert_eq!(subject.chars().count(), MAX_FIELD + 1);
}

#[test]
fn only_the_start_of_a_message_is_read() {
    let mut message = PLAIN.to_vec();
    message.resize(4 << 20, b'x');
    let (found, read) = counted("a.eml", None, &message);
    assert_eq!(found, Some(of(PLAIN)));
    // The look for header lines and the header itself.
    assert!(read <= 16 * 1024, "{read}");

    // A header without end is given up.
    let mut message = b"Subject: a\n".to_vec();
    message.extend(b"X-Long: y\n".repeat(20_000));
    message.extend(b"From: late@example.org\n\n");
    let (found, read) = counted("a.eml", None, &message);
    assert_eq!(found, Some(expect("", "a", None)));
    assert!(read <= (HEADER_LIMIT + 16 * 1024) as u64, "{read}");
}

#[test]
fn compressed_and_encrypted_messages() {
    let gzip = {
        let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        out.write_all(PLAIN).unwrap();
        out.finish().unwrap()
    };
    let lz4 = {
        let mut out = b"Dovecot-LZ4\x0d\x2a\x9b\xc5\0\x01\0\0".to_vec();
        for chunk in PLAIN.chunks(14) {
            out.extend(u32::try_from(chunk.len() + 1).unwrap().to_be_bytes());
            out.push(u8::try_from(chunk.len()).unwrap() << 4);
            out.extend(chunk);
        }
        out
    };
    let name = "1700000000.M1P2.host,S=1:2,S";
    for packed in [gzip.clone(), zstd::encode_all(PLAIN, 1).unwrap(), lz4] {
        assert_eq!(fields(name, &packed), Some(of(PLAIN)));
    }
    // Damaged: what can be read, or nothing; no error.
    assert!(fields(name, &gzip[..gzip.len() / 2]).is_some());
    assert_eq!(
        fields(name, b"CRYPTED\x03\x07secret"),
        Some(MessageFields::default())
    );
}

#[test]
fn files_that_are_no_messages_are_not_opened_for_their_name() {
    for (name, folder) in [
        ("a.txt", "cur"),
        ("1700000000.M1P2.host", "tmp"),
        ("1700000000.backup.tar.gz", "cur"),
    ] {
        assert!(!may_be_message(name, Some(folder)), "{name}");
        assert_eq!(counted(name, Some(folder), PLAIN), (None, 0), "{name}");
    }
    assert!(may_be_message("1700000000.M1P2.host", Some("new")));
    assert_eq!(fields("a.eml", b"Just a text\n"), None);
    assert_eq!(fields("1700000000.M1P2.host", b"Just a text\n"), None);
    assert_eq!(fields("a.msg", PLAIN), None);
}

#[test]
fn messages_of_outlook() {
    let found = fields("a.msg", &builder::message().file()).unwrap();
    assert_eq!(found, expect("Ann", "Grüße", Some(DATE)));

    // The address without a name, and nothing made of a name in brackets.
    let message = Mapi::default()
        .text(0x37, "s")
        .text(0x5D01, "ann@example.org");
    assert_eq!(
        fields("a.msg", &message.file()).unwrap().sender.as_deref(),
        Some("ann@example.org")
    );
    let message = Mapi::default().text(0x0C1A, "Ann (Sales)");
    assert_eq!(
        fields("a.msg", &message.file()).unwrap().sender.as_deref(),
        Some("Ann (Sales)")
    );
    // Only the kept header says who and when.
    let message = Mapi::default().text(
        0x7D,
        "From: Bo <bo@example.org>\r\nSubject: kept\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\n",
    );
    assert_eq!(
        fields("a.msg", &message.file()),
        Some(expect("Bo", "kept", Some(DATE)))
    );
    // No date anywhere.
    assert_eq!(
        fields("a.msg", &Mapi::default().text(0x37, "s").file()),
        Some(expect("", "s", None))
    );
}

proptest! {
    /// Damaged messages of Outlook and headers: no panic, and clean values.
    #[test]
    fn damaged_files_give_clean_values(
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
        cut in prop::option::of(any::<prop::sample::Index>()),
        outlook in any::<bool>(),
    ) {
        let mut data = if outlook {
            builder::message().file()
        } else {
            PLAIN.to_vec()
        };
        for (at, value) in &flips {
            let at = at.index(data.len());
            data[at] = *value;
        }
        if let Some(cut) = cut {
            data.truncate(cut.index(data.len()));
        }
        let name = if outlook { "a.msg" } else { "a.eml" };
        let reader = Box::new(Cursor::new(data));
        if let Ok(Some(found)) = message_fields(name, None, reader, &CancelToken::default()) {
            for text in [found.sender, found.subject].into_iter().flatten() {
                prop_assert!(text.chars().count() <= MAX_FIELD + 1);
                prop_assert!(!text.chars().any(char::is_control), "{text:?}");
            }
        }
    }
}
