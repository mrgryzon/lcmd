use std::collections::HashMap;
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::*;
use crate::{Attrs, LocalVfs, Properties};

fn entry(name: &str, kind: EntryKind, size: Option<u64>) -> Arc<Entry> {
    Arc::new(Entry {
        name: name.into(),
        location: Location::local(format!("/x/{name}")),
        kind,
        size,
        modified: Some(UNIX_EPOCH + Duration::from_secs(1_766_398_530)),
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    })
}

fn file(name: &str, size: u64) -> Row {
    Row {
        entry: entry(name, EntryKind::File, Some(size)),
        comment: None,
    }
}

fn options<'a>(
    columns: &'a [Column],
    format: Format,
    folder_sizes: &'a HashMap<EntryKey, u64>,
) -> RenderOptions<'a> {
    RenderOptions {
        columns,
        format,
        sizes: SizeStyle::Bytes,
        size_format: SizeFormat::AutoIec,
        header: false,
        date: &iso8601_utc,
        custom: &|id, entry| format!("{id}:{}", entry.name.to_string_lossy()),
        custom_title: &|id| id.to_uppercase(),
        folder_sizes,
    }
}

fn text(rows: &[Row], columns: &[Column], format: Format, header: bool) -> String {
    let none = HashMap::new();
    let mut options = options(columns, format, &none);
    options.header = header;
    render(rows, &options)
}

#[test]
fn csv_quotes_fields_with_comma_quote_and_line_breaks() {
    let cases = [
        ("plain", "plain"),
        ("a,b", "\"a,b\""),
        ("say \"hi\"", "\"say \"\"hi\"\"\""),
        ("two\nlines", "\"two\nlines\""),
        ("cr\rin", "\"cr\rin\""),
        (" spaced ", " spaced "),
        ("", ""),
        ("\"", "\"\"\"\""),
    ];
    for (field, expected) in cases {
        assert_eq!(csv_field(field), expected, "{field:?}");
    }
}

#[test]
fn csv_records_end_in_crlf_and_start_with_a_header() {
    let rows = [file("a,b.txt", 10), file("c.txt", 2)];
    let out = text(&rows, &[Column::Name, Column::Size], Format::Csv, true);
    assert_eq!(out, "Name,Size\r\n\"a,b.txt\",10\r\nc.txt,2\r\n");
}

#[test]
fn tsv_escapes_tabs_line_breaks_and_backslashes() {
    let rows = [file("a\tb\nc\\d", 1)];
    let out = text(&rows, &[Column::Name, Column::Size], Format::Tsv, false);
    assert_eq!(out, "a\\tb\\nc\\\\d\t1\n");
    assert_eq!(unescape_tsv("a\\tb\\nc\\\\d"), "a\tb\nc\\d");
    assert_eq!(unescape_tsv("odd\\x\\"), "odd\\x\\");
}

#[test]
fn lines_write_the_first_column_only_and_no_header() {
    let rows = [file("a.txt", 1), file("b.txt", 2)];
    let out = text(&rows, &[Column::Path, Column::Name], Format::Lines, true);
    assert_eq!(out, "/x/a.txt\n/x/b.txt\n");
}

#[test]
fn lines_replace_control_characters() {
    let rows = [file("a\nb", 1)];
    let out = text(&rows, &[Column::Name], Format::Lines, false);
    assert_eq!(out, "a\u{fffd}b\n");
}

#[test]
fn text_aligns_columns_by_display_width() {
    let rows = [
        file("short", 5),
        file("日本語.txt", 12345),
        file("e\u{301}.c", 7),
    ];
    let out = text(&rows, &[Column::Name, Column::Size], Format::Text, true);
    let lines: Vec<&str> = out.lines().collect();
    // The widest name is 日本語.txt: 3 wide characters (6 columns) and 4 more
    // = 10 columns; the widest size has 5 digits; the gap is 2 columns.
    assert_eq!(lines[0], format!("Name{}Size", " ".repeat(9)));
    assert_eq!(lines[1], format!("short{}5", " ".repeat(11)));
    assert_eq!(lines[2], "日本語.txt  12345");
    assert_eq!(lines[3], format!("e\u{301}.c{}7", " ".repeat(13)));
    assert!(lines.iter().all(|line| !line.ends_with(' ')));
}

#[test]
fn text_does_not_pad_a_last_left_aligned_column() {
    let rows = [file("a", 1), file("bbb", 1)];
    let out = text(&rows, &[Column::Size, Column::Name], Format::Text, false);
    assert_eq!(out, "1  a\n1  bbb\n");
}

#[test]
fn sizes_in_bytes_or_human_readable() {
    let rows = [file("a", 1_572_864)];
    let none = HashMap::new();
    let mut o = options(&[Column::Size], Format::Lines, &none);
    assert_eq!(render(&rows, &o), "1572864\n");
    o.sizes = SizeStyle::Human;
    assert_eq!(render(&rows, &o), "1.50 MiB\n");
    // The grouped byte format is no human-readable one: binary units instead.
    o.size_format = SizeFormat::Bytes;
    assert_eq!(render(&rows, &o), "1.50 MiB\n");
    o.size_format = SizeFormat::AutoSi;
    assert_eq!(render(&rows, &o), "1.57 MB\n");
}

#[test]
fn folders_have_a_size_only_when_it_was_calculated() {
    let folder = entry("d", EntryKind::Dir, Some(4096));
    let rows = [Row {
        entry: folder.clone(),
        comment: None,
    }];
    let mut sizes = HashMap::new();
    let o = options(&[Column::Size], Format::Lines, &sizes);
    assert_eq!(render(&rows, &o), "\n");
    sizes.insert(folder.key(), 99);
    let o = options(&[Column::Size], Format::Lines, &sizes);
    assert_eq!(render(&rows, &o), "99\n");
}

#[test]
fn dates_come_from_the_given_formatter() {
    let rows = [file("a", 1)];
    let none = HashMap::new();
    let mut o = options(&[Column::Modified], Format::Lines, &none);
    assert_eq!(render(&rows, &o), "2025-12-22T10:15:30Z\n");
    let panel = |_: SystemTime| "22.12.2025 11:15".to_owned();
    o.date = &panel;
    assert_eq!(render(&rows, &o), "22.12.2025 11:15\n");
    let mut undated = file("b", 1);
    Arc::make_mut(&mut undated.entry).modified = None;
    assert_eq!(render(&[undated], &o), "\n");
}

#[test]
fn iso_utc_handles_the_epoch_leap_days_and_times_before_it() {
    let at = |seconds: i64| {
        iso8601_utc(if seconds >= 0 {
            UNIX_EPOCH + Duration::from_secs(seconds.unsigned_abs())
        } else {
            UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
        })
    };
    assert_eq!(at(0), "1970-01-01T00:00:00Z");
    assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(at(1_709_251_199), "2024-02-29T23:59:59Z");
    assert_eq!(at(-1), "1969-12-31T23:59:59Z");
    assert_eq!(at(4_102_444_800), "2100-01-01T00:00:00Z");
}

#[test]
fn custom_columns_and_comments_are_written() {
    let rows = [Row {
        entry: entry("a", EntryKind::File, Some(1)),
        comment: Some("a, \"quoted\" note".to_owned()),
    }];
    let columns = [Column::Custom("owner".to_owned()), Column::Comment];
    let out = text(&rows, &columns, Format::Csv, true);
    assert_eq!(
        out,
        "OWNER,Comment\r\nowner:a,\"a, \"\"quoted\"\" note\"\r\n"
    );
}

#[test]
fn attributes_show_permissions_or_windows_letters() {
    let mut item = (*entry("a", EntryKind::File, Some(1))).clone();
    item.attrs.unix_mode = Some(0o100_644);
    assert_eq!(attributes_text(&item), "-rw-r--r--");
    item.kind = EntryKind::Dir;
    item.attrs.unix_mode = Some(0o4755);
    assert_eq!(attributes_text(&item), "drwsr-xr-x");
    item.attrs.unix_mode = None;
    item.attrs.windows_flags = win_attr::READONLY | win_attr::ARCHIVE;
    assert_eq!(attributes_text(&item), "RA");
    item.attrs.windows_flags = 0;
    assert_eq!(attributes_text(&item), "");
    item.attrs.readonly = true;
    assert_eq!(attributes_text(&item), "R");
}

#[test]
fn non_utf8_names_are_written_lossily() {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let mut item = (*entry("x", EntryKind::File, Some(1))).clone();
        item.name = OsString::from_vec(b"bad\xffname".to_vec());
        let rows = [Row {
            entry: Arc::new(item),
            comment: None,
        }];
        assert_eq!(
            text(&rows, &[Column::Name], Format::Csv, false),
            "bad\u{fffd}name\r\n"
        );
    }
}

#[test]
fn config_columns_skip_unknown_ids_and_repeats() {
    let config = FileListConfig {
        columns: ["name", "bogus", "custom:owner", "name", "size"]
            .map(str::to_owned)
            .to_vec(),
        ..FileListConfig::default()
    };
    assert_eq!(
        config.columns(),
        vec![
            Column::Name,
            Column::Custom("owner".to_owned()),
            Column::Size
        ]
    );
    for column in Column::BUILT_IN {
        assert_eq!(Column::from_id(&column.id()), Some(column));
    }
}

#[test]
fn config_round_trips_and_unknown_values_use_defaults() {
    let config = FileListConfig {
        columns: vec!["path".to_owned()],
        format: Format::Tsv,
        sizes: SizeStyle::Human,
        dates: DateStyle::Panel,
        header: false,
        recursive: true,
    };
    let text = toml::to_string(&config).unwrap();
    assert_eq!(toml::from_str::<FileListConfig>(&text).unwrap(), config);
    assert_eq!(
        toml::from_str::<FileListConfig>("").unwrap(),
        FileListConfig::default()
    );
}

#[test]
fn default_file_names_follow_the_format() {
    assert_eq!(Format::Csv.default_file_name(), "file-list.csv");
    assert_eq!(Format::Tsv.default_file_name(), "file-list.tsv");
    assert_eq!(Format::Text.default_file_name(), "file-list.txt");
    assert_eq!(Format::Lines.default_file_name(), "file-list.txt");
}

// --- collect ---------------------------------------------------------------

fn local(location: &Location) -> Arc<dyn Vfs> {
    let _ = location;
    Arc::new(LocalVfs)
}

fn list_dir(path: &std::path::Path) -> Vec<Arc<Entry>> {
    let mut found = Vec::new();
    LocalVfs
        .read_dir(
            &Location::local(path),
            &CancelToken::default(),
            &mut |batch| {
                found.extend(batch.into_iter().map(Arc::new));
            },
        )
        .unwrap();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

fn names(entries: &Collected, root: &std::path::Path) -> Vec<String> {
    entries
        .entries
        .iter()
        .map(|entry| match &entry.location {
            Location::Local(path) => path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/"),
            other => other.to_string(),
        })
        .collect()
}

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("b/inner")).unwrap();
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::write(root.join("top.txt"), "t").unwrap();
    std::fs::write(root.join("b/two.txt"), "22").unwrap();
    std::fs::write(root.join("b/One.txt"), "1").unwrap();
    std::fs::write(root.join("b/inner/deep.txt"), "d").unwrap();
    dir
}

#[test]
fn collect_without_recursion_keeps_the_given_items() {
    let dir = tree();
    let given = list_dir(dir.path());
    let found = collect(&given, false, &local, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(names(&found, dir.path()), ["a", "b", "top.txt"]);
    assert_eq!(found.unreadable, 0);
}

#[test]
fn collect_recursively_follows_each_folder_right_after_itself() {
    let dir = tree();
    let given = list_dir(dir.path());
    let mut seen = Vec::new();
    let found = collect(
        &given,
        true,
        &local,
        &CancelToken::default(),
        &mut |count| seen.push(count),
    )
    .unwrap();
    assert_eq!(
        names(&found, dir.path()),
        [
            "a",
            "b",
            "b/inner",
            "b/inner/deep.txt",
            "b/One.txt",
            "b/two.txt",
            "top.txt"
        ]
    );
    assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]));
}

#[test]
fn collect_drops_the_parent_entry_and_does_not_follow_links() {
    let dir = tree();
    let mut given = list_dir(dir.path());
    given.push(entry("..", EntryKind::Dir, None));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("b"), dir.path().join("link")).unwrap();
        given = list_dir(dir.path());
    }
    let found = collect(&given, true, &local, &CancelToken::default(), &mut |_| {}).unwrap();
    let all = names(&found, dir.path());
    assert!(!all.iter().any(|name| name.ends_with("..")));
    assert!(!all.iter().any(|name| name.starts_with("link/")));
}

#[test]
fn collect_counts_a_folder_it_cannot_read_and_goes_on() {
    let dir = tree();
    let mut given = list_dir(dir.path());
    given.push(Arc::new(Entry {
        location: Location::local(dir.path().join("missing")),
        ..(*entry("missing", EntryKind::Dir, None)).clone()
    }));
    let found = collect(&given, true, &local, &CancelToken::default(), &mut |_| {}).unwrap();
    assert_eq!(found.unreadable, 1);
    assert!(found.entries.len() >= 8);
}

#[test]
fn collect_stops_when_cancelled() {
    let dir = tree();
    let given = list_dir(dir.path());
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = collect(&given, true, &local, &cancel, &mut |_| {});
    assert!(matches!(result, Err(VfsError::Cancelled)));
}

#[test]
fn collect_cancelled_in_the_middle_of_a_walk() {
    let dir = tree();
    let given = list_dir(dir.path());
    let cancel = CancelToken::default();
    let token = cancel.clone();
    let result = collect(&given, true, &local, &cancel, &mut |count| {
        if count >= 3 {
            token.cancel();
        }
    });
    assert!(matches!(result, Err(VfsError::Cancelled)));
}

#[test]
fn comments_come_from_descript_ion_per_folder() {
    let dir = tree();
    std::fs::write(
        dir.path().join("descript.ion"),
        "top.txt The top file\r\n\"b\" the b folder\r\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("b/descript.ion"), "two.txt second\r\n").unwrap();
    let given = list_dir(dir.path());
    let found = collect(&given, true, &local, &CancelToken::default(), &mut |_| {}).unwrap();
    let config = CommentsConfig::default();
    let got = read_comments(&found.entries, &config, &local, &CancelToken::default());
    let by_name: HashMap<String, Option<String>> =
        names(&found, dir.path()).into_iter().zip(got).collect();
    assert_eq!(by_name["top.txt"].as_deref(), Some("The top file"));
    assert_eq!(by_name["b"].as_deref(), Some("the b folder"));
    assert_eq!(by_name["b/two.txt"].as_deref(), Some("second"));
    assert_eq!(by_name["b/One.txt"], None);
    assert_eq!(found.entries.len(), by_name.len());
}

// --- round trips -----------------------------------------------------------

/// Parses CSV by RFC 4180: quoted fields with doubled quotes, CRLF or LF
/// between records.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            ',' => record.push(std::mem::take(&mut field)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            other => field.push(other),
        }
    }
    assert!(!quoted, "unterminated quote");
    assert!(field.is_empty() && record.is_empty(), "no final line end");
    records
}

fn field_strategy() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just(','),
            Just('"'),
            Just('\r'),
            Just('\n'),
            Just('\t'),
            Just('\\'),
            Just(' '),
            any::<char>(),
        ],
        0..12,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

proptest! {
    #[test]
    fn csv_output_parses_back_to_the_same_fields(
        records in prop::collection::vec(prop::collection::vec(field_strategy(), 1..5), 1..8)
    ) {
        // A record of one empty field is a blank line, which a CSV reader may
        // skip; the export never writes one because a name is never empty.
        prop_assume!(records.iter().all(|record| record.len() > 1 || !record[0].is_empty()));
        let text: String = records.iter().map(|record| csv_record(record) + "\r\n").collect();
        prop_assert_eq!(parse_csv(&text), records);
    }

    #[test]
    fn tsv_escaping_round_trips_and_has_no_stray_separators(field in field_strategy()) {
        let escaped = escape_tsv(&field);
        prop_assert!(!escaped.contains(['\t', '\n', '\r']));
        prop_assert_eq!(unescape_tsv(&escaped), field);
    }

    #[test]
    fn rendered_csv_of_names_parses_back(names in prop::collection::vec(field_strategy(), 1..6)) {
        prop_assume!(names.iter().all(|name| !name.is_empty()));
        let rows: Vec<Row> = names
            .iter()
            .map(|name| Row { entry: entry(name, EntryKind::File, Some(1)), comment: None })
            .collect();
        let out = text(&rows, &[Column::Name, Column::Size], Format::Csv, false);
        let parsed = parse_csv(&out);
        prop_assert_eq!(parsed.len(), names.len());
        for (record, name) in parsed.iter().zip(&names) {
            // A "/" in a generated name cannot occur in a real one; the entry
            // keeps the string as given, so the name column is exact.
            prop_assert_eq!(&record[0], name);
            prop_assert_eq!(&record[1], "1");
        }
    }
}
