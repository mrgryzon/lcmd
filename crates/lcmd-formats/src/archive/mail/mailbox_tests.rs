use std::io::Cursor;
use std::time::UNIX_EPOCH;

use proptest::prelude::*;

use super::mailbox::{MailboxName, Messages, is_mailbox};
use crate::vfs::CancelToken;

/// A separator with a date.
const LINE: &str = "From ann@example.org Tue Nov 14 22:13:20 2023\n";

/// The names, contents and times (in seconds) of the messages in `data`.
fn messages(data: &[u8]) -> Vec<(String, String, Option<u64>)> {
    let mut messages = Messages::new(Cursor::new(data), data.len() as u64, CancelToken::default());
    let mut found = Vec::new();
    while let Some(message) = messages.next().unwrap() {
        let start = usize::try_from(message.start).unwrap();
        let end = start + usize::try_from(message.len).unwrap();
        found.push((
            message.name,
            String::from_utf8_lossy(&data[start..end]).into_owned(),
            message
                .time
                .map(|time| time.duration_since(UNIX_EPOCH).unwrap().as_secs()),
        ));
    }
    found
}

fn contents(data: &str) -> Vec<String> {
    messages(data.as_bytes())
        .into_iter()
        .map(|(_, contents, _)| contents)
        .collect()
}

fn names(data: &str) -> Vec<String> {
    messages(data.as_bytes())
        .into_iter()
        .map(|(name, ..)| name)
        .collect()
}

#[test]
fn messages_are_given_as_they_are_stored() {
    for end in ["\n", "\r\n"] {
        let first = "Subject: a\n\ntext\n>From here\n>>From there\n".replace('\n', end);
        let second = "Subject: b\n\n\n\nFrom now on, nothing.\n".replace('\n', end);
        let line = LINE.replace('\n', end);
        let mailbox = format!("{line}{first}{end}{line}{second}{end}");
        assert_eq!(contents(&mailbox), [&*first, &*second]);
        // Without the last empty line, and without the line end before it.
        let cut = mailbox.strip_suffix(end).unwrap();
        assert_eq!(contents(cut), [&*first, &*second]);
        let cut = cut.strip_suffix(end).unwrap();
        assert_eq!(contents(cut), [&*first, second.strip_suffix(end).unwrap()]);
    }
    // A header only: the empty line after it is a part of the message.
    let mailbox = format!("{LINE}A: b\n\n{LINE}A: c\n\n\n{LINE}A: d\n");
    assert_eq!(contents(&mailbox), ["A: b\n\n", "A: c\n\n", "A: d\n"]);
    // No empty line between the messages.
    let mailbox = format!("{LINE}A: b\n\ntext\n{LINE}A: c\n");
    assert_eq!(contents(&mailbox), ["A: b\n\ntext\n", "A: c\n"]);
}

#[test]
fn only_a_date_and_a_header_field_make_a_separator() {
    for line in [
        "ann@example.org Tue Nov 14 22:13:20 2023",
        "ann@example.org  Tue Nov  4 22:13:20 2023",
        "- Tue Nov 14 22:13:20 2023",
        "MAILER DAEMON Tue Nov 14 22:13 2023",
        "ann Tue Nov 14 22:13:20 CET 2023",
        "1234@xxx Tue Nov 14 22:13:20 +0000 2023",
        "ann Tue Nov 14 22:13:20 2023 +0100",
        "ann Tue Nov 14 22:13:20 2023 remote from host",
        "ann Tue, 14 Nov 2023 22:13:20 +0100",
        "Tue Nov 14 22:13:20 2023",
        "Tue Tue Nov 14 22:13:20 2023",
        "ann Thu Jan 1 00:00:00 1960",
    ] {
        assert!(
            is_mailbox(format!("From {line}\nTo: x\n").as_bytes()),
            "{line}"
        );
        assert!(
            is_mailbox(format!("From {line}\r\nTo: x").as_bytes()),
            "{line}"
        );
        assert!(
            is_mailbox(format!("From {line}\n>From a b\nTo: x").as_bytes()),
            "{line}"
        );
        for after in ["", "\n\nTo: x\n", "\ntext\n", "\nFrom now: x\n"] {
            assert!(
                !is_mailbox(format!("From {line}{after}").as_bytes()),
                "{line}{after}"
            );
        }
    }
    for line in [
        "From: ann@example.org\nTo: x\n",
        "From Tuesday on we meet at 10:00.\nTo: x\n",
        "From Tue Nov 14 on\nTo: x\n",
        "From ann Tue Nov 14 25:13:20 2023\nTo: x\n",
        "From ann Tue Nov 14 22:61:20 2023\nTo: x\n",
        "From ann Tue Nov 34 22:13:20 2023\nTo: x\n",
        "From ann Tue Nov 14 22:13:20\nTo: x\n",
        "From ann Tue Foo 14 22:13:20 2023\nTo: x\n",
        "From \nTo: x\n",
        "From - \nTo: x\n",
        "From",
        "",
        "\n",
    ] {
        assert!(!is_mailbox(line.as_bytes()), "{line}");
    }
    let long = format!(
        "From {} Tue Nov 14 22:13:20 2023\nTo: x\n",
        "a".repeat(1000)
    );
    assert!(!is_mailbox(long.as_bytes()));
    // Thunderbird without a date.
    assert!(is_mailbox(b"From \r\nX-Mozilla-Status: 0001\r\n"));
    assert!(is_mailbox(b"From - \nX-Mozilla-Status: 0001\n"));
}

#[test]
fn a_length_counts_only_when_it_is_right() {
    let inner = format!("one\n\n{LINE}Subject: quoted\n\ntwo\n");
    let sized = |length: &str| format!("{LINE}Content-Length: {length}\n\n{inner}\n{LINE}A: b\n");
    let body = inner.len();
    let whole = format!("Content-Length: {body}\n\n{inner}");
    assert_eq!(contents(&sized(&body.to_string())), [&*whole, "A: b\n"]);
    // With the empty line, as some programs count.
    let whole = format!("Content-Length: {}\n\n{inner}\n", body + 1);
    assert_eq!(
        contents(&sized(&(body + 1).to_string())),
        [&*whole, "A: b\n"]
    );
    for wrong in [
        "0",
        "-1",
        "+3",
        "x",
        "",
        "3",
        "99999999999999999999999999",
        "18446744073709551615",
        &(body - 1).to_string(),
        &(body + 2).to_string(),
        &(body + 4).to_string(),
    ] {
        let found = contents(&sized(wrong));
        assert_eq!(found.len(), 3, "{wrong}");
        assert_eq!(found[0], format!("Content-Length: {wrong}\n\none\n"));
        assert_eq!(found[1], "Subject: quoted\n\ntwo\n");
    }
    // To the end of the file, with and without the last empty line.
    for end in ["", "\n"] {
        let mailbox = format!("{LINE}Content-Length: {body}\n\n{inner}{end}");
        assert_eq!(
            contents(&mailbox),
            [format!("Content-Length: {body}\n\n{inner}")]
        );
    }
    // A wrong length, and right ones in what it covers.
    let second = format!("Content-Length: {body}\n\n{inner}");
    let mailbox = format!(
        "{LINE}Content-Length: 400\n\nx\n\n{LINE}{second}\n{LINE}A: b\n\n{}",
        "y".repeat(500)
    );
    assert_eq!(contents(&mailbox)[1], second);
    assert_eq!(contents(&mailbox).len(), 3);
}

#[test]
fn messages_are_named_after_time_sender_and_subject() {
    let mailbox = format!(
        "{LINE}From: \"K, Ann\" <ann@example.org>\nSubject: =?utf-8?q?Gr=C3=BC=C3=9Fe?=: a/b\n\
         Date: Tue, 14 Nov 2023 23:13:21 +0100\n\nx\n\n\
         {LINE}From: ann@example.org\nX-Mozilla-Status: 0009\n\n\n\
         {LINE}From: \u{202e}{}\nSubject: {}\nX-Mozilla-Status: 0001\n\n\n\
         From - \nX-Mozilla-Status: 0000\n\n",
        "ż".repeat(100),
        "ó".repeat(300),
    );
    let found = messages(mailbox.as_bytes());
    let names: Vec<&str> = found.iter().map(|(name, ..)| name.as_str()).collect();
    assert_eq!(names[0], "2023-11-14 22.13.21 K, Ann - Grüße_ a_b.eml");
    assert_eq!(
        names[1],
        "2023-11-14 22.13.20 ann@example.org - (no subject) (deleted).eml"
    );
    assert!(names[2].starts_with(&format!("2023-11-14 22.13.20 {} - ó", "ż".repeat(30))));
    assert!(names[2].len() <= 200 && names[2].ends_with("ó.eml"));
    assert_eq!(
        names[3],
        "0000-00-00 00.00.00 (no sender) - (no subject).eml"
    );
    let times: Vec<Option<u64>> = found.iter().map(|(.., time)| *time).collect();
    assert_eq!(
        times,
        [
            Some(1_700_000_001),
            Some(1_700_000_000),
            Some(1_700_000_000),
            None
        ]
    );
}

#[test]
fn the_message_of_the_mail_server_for_itself_is_left_out() {
    let internal = "Date: 14 Nov 2023 22:13:20 +0100\n\
        From: Mail System Internal Data <MAILER-DAEMON@host>\n\
        Subject: DON'T DELETE THIS MESSAGE -- FOLDER INTERNAL DATA\n\
        X-IMAP: 1700000000 0000000001\nStatus: RO\n\nThis text is part of the format.\n\n";
    let mailbox = format!("{LINE}{internal}{LINE}Subject: a\n\n\n");
    assert_eq!(names(&mailbox).len(), 1);
    assert_eq!(names(&format!("{LINE}{internal}")), Vec::<String>::new());
    // Only the first, and only with the data in it.
    let later = format!("{LINE}Subject: a\n\n\n{LINE}{internal}");
    assert_eq!(names(&later).len(), 2);
    assert_eq!(names(&mailbox.replace("X-IMAP", "X-Other")).len(), 2);
}

#[test]
fn separators_are_found_wherever_the_window_ends() {
    // Around the size of the window, byte for byte.
    for filler in (1024 * 1024 - 300..1024 * 1024 + 20).step_by(7) {
        for end in ["\n", "\r\n"] {
            let line = LINE.replace('\n', end);
            let first = format!("A: b{end}{end}{}{end}", "x".repeat(filler));
            let mailbox = format!("{line}{first}{end}{line}A: c{end}");
            assert_eq!(contents(&mailbox), [first, format!("A: c{end}")]);
        }
    }
}

#[test]
fn names_tell_which_files_may_be_mailboxes() {
    use MailboxName::{Marked, Unmarked};
    for (name, folder, expected) in [
        ("a.mbox", None, Some(Marked)),
        ("A.MBX", None, Some(Marked)),
        ("1700000000.old.mbox", None, Some(Marked)),
        ("Sent", None, Some(Unmarked)),
        (".Sent", None, Some(Unmarked)),
        ("żółw", None, Some(Unmarked)),
        ("ż.x", None, None),
        ("ann.smith", None, None),
        ("ann.smith", Some("mail"), Some(Unmarked)),
        ("Sent.old", Some("Archives.sbd"), Some(Unmarked)),
        // As the parts of a disk image are called.
        ("Sent.2023", Some("Archives.sbd"), None),
        ("a.zip", Some("mail"), None),
        ("a.eml", Some("mail"), None),
        ("1700000000.M1P2.host", Some("mail"), None),
        ("notes.txt", Some("docs"), None),
        ("", None, None),
        (".", None, Some(Unmarked)),
    ] {
        assert_eq!(MailboxName::of(name, folder), expected, "{name}");
    }
}

/// The messages by the rule, found by looking at the whole file: only without lengths.
fn simple(data: &str) -> Vec<String> {
    let mut starts: Vec<usize> = data
        .match_indices("From ")
        .map(|(at, _)| at)
        .filter(|&at| at == 0 || data.as_bytes()[at - 1] == b'\n')
        .filter(|&at| is_mailbox(&data.as_bytes()[at..]))
        .collect();
    starts.push(data.len());
    starts
        .windows(2)
        .map(|pair| {
            let message = &data[pair[0]..pair[1]];
            let message = &message[message.find('\n').unwrap() + 1..];
            let header = message.find("\n\n").map_or(0, |end| end + 2);
            let header = if message.starts_with('\n') { 1 } else { header };
            match message.strip_suffix('\n') {
                Some(shorter) if message.ends_with("\n\n") && shorter.len() >= header => shorter,
                _ => message,
            }
            .to_owned()
        })
        .collect()
}

proptest! {
    #[test]
    fn messages_are_those_of_the_simple_rule(
        lines in prop::collection::vec(prop::sample::select(vec![
            "", "", LINE.trim_end(), LINE.trim_end(), "A: b", "Subject: x", "text",
            "From here", ">From there", " folded",
        ]), 0..40),
    ) {
        let data = format!("{LINE}A: b\n{}\n", lines.join("\n"));
        prop_assert_eq!(contents(&data), simple(&data));
    }

    #[test]
    fn messages_never_overlap(
        pieces in prop::collection::vec(prop_oneof![
            Just(LINE.to_owned()),
            Just("\n".to_owned()),
            Just("From: a\n".to_owned()),
            (0_u32..300).prop_map(|length| format!("Content-Length: {length}\n")),
            "[a-z\r\n: ]{0,30}",
        ], 0..40),
    ) {
        let data = pieces.concat();
        let mut messages = Messages::new(
            Cursor::new(data.as_bytes()), data.len() as u64, CancelToken::default(),
        );
        let mut last = 0;
        while let Some(message) = messages.next().unwrap() {
            prop_assert!(message.start >= last);
            last = message.start + message.len;
            prop_assert!(last <= data.len() as u64);
        }
    }
}

#[test]
fn reading_stops_when_cancelled() {
    let cancel = CancelToken::default();
    cancel.cancel();
    let data = LINE.as_bytes();
    assert!(
        Messages::new(Cursor::new(data), 1000, cancel)
            .next()
            .is_err()
    );
}
