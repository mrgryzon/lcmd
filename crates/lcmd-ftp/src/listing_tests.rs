use super::*;

/// 2026-12-24 12:00 UTC.
const NOW: i64 = 1_798_113_600;

fn at(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> Option<i64> {
    time::seconds((year, month, day), (hour, minute, 0))
}

fn list(line: &str) -> Listed {
    match parse_list(line.as_bytes(), false, NOW) {
        Some(Line::Entry(entry)) => entry,
        other => panic!("{line}: {other:?}"),
    }
}

#[test]
fn the_day_of_the_tests() {
    assert_eq!(at(2026, 12, 24, 12, 0), Some(NOW));
}

#[test]
fn unix_lines() {
    // (line, name, size, time, mode)
    let table = [
        (
            "-rw-r--r--    1 1000     1000      3000000 Dec 24 11:36 up0.bin",
            "up0.bin",
            Some(3_000_000),
            at(2026, 12, 24, 11, 36),
            0o644,
        ),
        // A year; a name with spaces at its start and inside.
        (
            "-rwxr-x---  1 user group 5 Feb  3  2019   two  spaces ",
            "  two  spaces ",
            Some(5),
            at(2019, 2, 3, 0, 0),
            0o750,
        ),
        // No year and later in the year than now: last year.
        (
            "-rw-r--r--+ 1 user group 5 Dec 31 23:59 x",
            "x",
            Some(5),
            at(2025, 12, 31, 23, 59),
            0o644,
        ),
        // No group, no link count, a group with a space.
        (
            "-rw-r--r-- 1 user 5 Jan  1 00:00 x",
            "x",
            Some(5),
            at(2026, 1, 1, 0, 0),
            0o644,
        ),
        (
            "-rw-r--r-- user group 5 Jan  1 00:00 x",
            "x",
            Some(5),
            at(2026, 1, 1, 0, 0),
            0o644,
        ),
        (
            "-rw-r--r--@ 1 user Domain Users 5 Jan  1 2020 12 Jan 2019",
            "12 Jan 2019",
            Some(5),
            at(2020, 1, 1, 0, 0),
            0o644,
        ),
        // Day before month, ISO dates, a month in another language.
        (
            "-rw-r--r-- 1 u g 5 24 Dec 2020 x",
            "x",
            Some(5),
            at(2020, 12, 24, 0, 0),
            0o644,
        ),
        (
            "-rw-r--r-- 1 u g 5 2020-12-24 10:30 x",
            "x",
            Some(5),
            at(2020, 12, 24, 10, 30),
            0o644,
        ),
        (
            "-rw-r--r-- 1 u g 5 grudnia 24 2020 x",
            "x",
            Some(5),
            None,
            0o644,
        ),
        (
            "-rwsr-Sr-t 1 u g 5 Jan  1 2020 x",
            "x",
            Some(5),
            at(2020, 1, 1, 0, 0),
            0o7745,
        ),
    ];
    for (line, name, size, modified, mode) in table {
        let entry = list(line);
        assert_eq!(entry.name, name.as_bytes(), "{line}");
        assert_eq!(entry.kind, Kind::File, "{line}");
        assert_eq!(entry.size, size, "{line}");
        assert_eq!(entry.modified, modified, "{line}");
        assert_eq!(entry.mode, Some(mode), "{line}");
        assert!(!entry.exact);
    }
    let numeric = list("-rw-r--r-- 1 1000 100 5 Jan  1 2020 x");
    assert_eq!((numeric.uid, numeric.gid), (Some(1000), Some(100)));
}

#[test]
fn unix_folders_links_and_devices() {
    let folder = list("drwxr-xr-x   2 0  0  4096 Dec 24 09:00 pub dir");
    assert_eq!((folder.kind, folder.size), (Kind::Dir, None));
    assert_eq!(folder.name, b"pub dir");
    let link = list("lrwxrwxrwx 1 0 0 7 Dec 24 09:00 a b -> ../c -> d");
    assert_eq!(link.name, b"a b");
    assert_eq!(link.kind, Kind::Link(b"../c -> d".to_vec()));
    assert_eq!(
        list("lrwxrwxrwx 1 0 0 7 Dec 24 09:00 hidden target").kind,
        Kind::Link(Vec::new())
    );
    for line in [
        "crw-rw-rw- 1 root root 1, 3 Dec 24 09:00 null",
        "brw-rw---- 1 root disk 259, 0 Dec 24 09:00 null",
        "prw-r--r-- 1 u g 0 Dec 24 09:00 null",
        "srwxr-xr-x 1 u g 0 Dec 24 09:00 null",
    ] {
        let entry = list(line);
        assert_eq!((entry.kind, entry.size), (Kind::Special, None), "{line}");
        assert_eq!(entry.name, b"null");
    }
}

#[test]
fn windows_lines() {
    let table = [
        (
            "12-24-26  02:36PM       <DIR>          New folder",
            "New folder",
            None,
            at(2026, 12, 24, 14, 36),
        ),
        (
            "01-02-2020  12:05AM                 1234 a file.txt",
            "a file.txt",
            Some(1234),
            at(2020, 1, 2, 0, 5),
        ),
        (
            "2020-01-02  13:05                 1234  x",
            " x",
            Some(1234),
            at(2020, 1, 2, 13, 5),
        ),
        (
            "02.01.2020  13:05         1,234 x",
            "x",
            Some(1234),
            at(2020, 1, 2, 13, 5),
        ),
        (
            "01/02/98  12:05 PM  <DIR> x",
            "x",
            None,
            at(1998, 1, 2, 12, 5),
        ),
        (
            "12-24-26  02:36PM       <DIR>            lead",
            "  lead",
            None,
            at(2026, 12, 24, 14, 36),
        ),
    ];
    for (line, name, size, modified) in table {
        let entry = list(line);
        assert_eq!(entry.name, name.as_bytes(), "{line}");
        assert_eq!(entry.size, size, "{line}");
        assert_eq!(entry.kind == Kind::Dir, size.is_none(), "{line}");
        assert_eq!(entry.modified, modified, "{line}");
    }
    let link = list("12-24-26  02:36PM    <JUNCTION>     here [C:\\there]");
    assert_eq!(link.name, b"here");
    assert_eq!(link.kind, Kind::Link(b"C:\\there".to_vec()));
}

#[test]
fn only_lines_that_are_no_files_are_skipped() {
    assert_eq!(parse_list(b"", false, NOW), Some(Line::Nothing));
    for total in [&b"total 12"[..], b"insgesamt 1,2K", b"total: 0"] {
        assert_eq!(parse_list(total, true, NOW), Some(Line::Nothing));
        assert_eq!(parse_list(total, false, NOW), None);
    }
    for itself in [
        &b"drwxr-xr-x   2 0  0  4096 Dec 24 09:00 ."[..],
        b"drwxr-xr-x   2 0  0  4096 Dec 24 09:00 ..",
        b"12-24-26  02:36PM       <DIR>          ..",
    ] {
        assert_eq!(parse_list(itself, false, NOW), Some(Line::Itself));
    }
    for unknown in [
        &b"ls: cannot open directory: Permission denied"[..],
        b"-rw-r--r-- 1 u g 5 Jan  1 2020",
        b"-rw-r--r-- 1 u g 5 Jan  1 2020 ",
        b"-rw-r--r-- 1 u g big Jan  1 2020 x",
        b"-rw-r--r-- 1 u g 99999999999999999999999 Jan  1 2020 x",
        b"-rwzr--r-- 1 u g 5 Jan  1 2020 x",
        b"report.txt",
        b"+i8388621.48594,m825718503,r,s280,\tdjb.html",
    ] {
        assert_eq!(
            parse_list(unknown, false, NOW),
            None,
            "{}",
            String::from_utf8_lossy(unknown)
        );
    }
}

fn facts(line: &[u8]) -> Listed {
    match parse_facts(line) {
        Some(Line::Entry(entry)) => entry,
        other => panic!("{other:?}"),
    }
}

#[test]
fn facts_of_mlsd() {
    let file = facts(
        b"Type=file;Size=25;Modify=20261224120000.5;UNIX.mode=0644;UNIX.uid=5;UNIX.gid=6;Perm=r;  a; b=c",
    );
    assert_eq!(file.name, b" a; b=c");
    assert_eq!(
        (file.size, file.modified, file.exact),
        (Some(25), Some(NOW), true)
    );
    assert_eq!(
        (file.mode, file.uid, file.gid),
        (Some(0o644), Some(5), Some(6))
    );
    let folder = facts(b"type=dir;sizd=4096;modify=x; pub");
    assert_eq!(
        (folder.kind, folder.size, folder.modified),
        (Kind::Dir, None, None)
    );
    assert_eq!(
        facts(b"type=OS.unix=slink:/a/b;size=3; l").kind,
        Kind::Link(b"/a/b".to_vec())
    );
    assert_eq!(
        facts(b"type=OS.unix=symlink; l").kind,
        Kind::Link(Vec::new())
    );
    assert_eq!(facts(b"type=OS.unix=chr-1/3; l").kind, Kind::Special);
    assert_eq!(facts(b" no facts").kind, Kind::File);
    assert_eq!(parse_facts(b"type=cdir;modify=1; /pub"), Some(Line::Itself));
    assert_eq!(parse_facts(b"type=pdir; .."), Some(Line::Itself));
    for bad in [
        &b"name"[..],
        b"type=file;",
        b"type=file; ",
        b"type=file name",
        b"file; x",
    ] {
        assert_eq!(parse_facts(bad), None, "{}", String::from_utf8_lossy(bad));
    }
}

fn read(format: Format, pieces: &[&[u8]]) -> Result<Vec<String>, BadListing> {
    let mut reader = ListingReader::new(format);
    for piece in pieces {
        reader.push(piece)?;
    }
    reader.finish()?;
    Ok(reader
        .entries
        .iter()
        .map(|entry| String::from_utf8_lossy(&entry.name).into_owned())
        .collect())
}

#[test]
fn listings_arrive_in_pieces_and_fail_as_a_whole() {
    let names = read(
        Format::List { now: NOW },
        &[
            b"total 8\r\n-rw-r--r-- 1 u g 5 Jan  1 20",
            b"20 one\r",
            b"\n-rw-r--r-- 1 u g 5 Jan  1 2020 two",
        ],
    );
    assert_eq!(names.unwrap(), ["one", "two"]);
    assert_eq!(
        read(
            Format::List { now: NOW },
            &[b"-rw-r--r-- 1 u g 5 Jan  1 2020 one\nwhat is this\n"]
        ),
        Err(BadListing::Line("what is this".to_owned()))
    );
    for name in ["../up", "a/b", "/etc/passwd", "a\0b"] {
        assert!(matches!(
            read(
                Format::Facts,
                &[format!("type=file; {name}\r\n").as_bytes()]
            ),
            Err(BadListing::Name(_))
        ));
        assert!(matches!(
            read(
                Format::List { now: NOW },
                &[format!("-rw-r--r-- 1 u g 5 Jan  1 2020 {name}\n").as_bytes()]
            ),
            Err(BadListing::Name(_))
        ));
    }
    // `..` as a file is no parent folder.
    assert!(matches!(
        read(Format::Facts, &[b"type=file; ..\r\n"]),
        Err(BadListing::Name(_))
    ));
    let long = vec![b'x'; 2 * MAX_LINE];
    assert!(matches!(
        read(Format::Facts, &[&long]),
        Err(BadListing::Line(_))
    ));
}

#[test]
fn a_folder_that_lists_itself_with_a_plain_type_is_left_out() {
    let mut reader = ListingReader::new(Format::Facts);
    reader
        .push(b"type=dir; .\r\ntype=dir; ..\r\ntype=file;size=1; a\r\n")
        .unwrap();
    reader.finish().unwrap();
    assert!(reader.saw_itself);
    assert_eq!(reader.entries.len(), 1);
    // The answer about one folder may call it so.
    assert_eq!(parse_stat(b" type=dir; .").unwrap().kind, Kind::Dir);
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(2000))]

    #[test]
    fn any_bytes_are_harmless(line in proptest::collection::vec(proptest::num::u8::ANY, 0..200)) {
        let _ = parse_list(&line, true, NOW);
        let _ = parse_facts(&line);
        let _ = read(Format::Facts, &[&line]);
        let _ = read(Format::List { now: NOW }, &[&line]);
    }

    /// A damaged listing is refused or gives names files can have.
    #[test]
    fn damaged_listings_give_no_impossible_names(
        cut in 0_usize..400,
        flips in proptest::collection::vec((0_usize..400, proptest::num::u8::ANY), 0..6),
        facts in proptest::bool::ANY,
    ) {
        let good: &[u8] = if facts {
            b"type=cdir; /\r\ntype=file;size=5;modify=20200101000000; one\r\ntype=dir;UNIX.mode=0755; two\r\ntype=OS.unix=slink:/x; three\r\n"
        } else {
            b"total 8\r\n-rw-r--r-- 1 1000 1000 5 Jan  1 2020 one\r\ndrwxr-xr-x 2 u g 4096 Dec 24 09:00 two\r\nlrwxrwxrwx 1 u g 3 Dec 24 09:00 three -> /x\r\n12-24-26  02:36PM       <DIR>          four\r\n"
        };
        let mut data = good[..good.len().min(cut)].to_vec();
        for (index, byte) in flips {
            if let Some(slot) = data.get_mut(index) {
                *slot = byte;
            }
        }
        let format = if facts { Format::Facts } else { Format::List { now: NOW } };
        let mut reader = ListingReader::new(format);
        if reader.push(&data).and_then(|()| reader.finish()).is_ok() {
            for entry in &reader.entries {
                proptest::prop_assert!(valid_name(&entry.name));
            }
        }
    }

    #[test]
    fn names_of_unix_listings_are_kept(name in "[ -.0-~]{1,40}") {
        proptest::prop_assume!(name != "." && name != "..");
        let entry = list(&format!("-rw-r--r--    1 ftp      ftp             5 Jan  1  2020 {name}"));
        proptest::prop_assert_eq!(entry.name, name.as_bytes());
    }
}
