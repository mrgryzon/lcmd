//! Every worked example of `docs/MULTI_RENAME.md`, `docs/SCRIPTING.md` and the
//! search recipes of `docs/guide/search.md`, run on fixed entries. If a
//! documented result changes, the documentation must change with it.

#![allow(
    clippy::too_many_lines,
    clippy::assert_is_empty,
    clippy::unnecessary_wraps
)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::rename::{
    ExtensionMode, MediaCache, RenameCase, RenameCounter, RenamePipeline, RenamePlan, RenameSpec,
    SearchReplace, read_media_batch,
};
use lcmd_core::script::{ScriptEngine, Template};
#[path = "support/media_files.rs"]
mod media_files;
use lcmd_core::{
    Attrs, CancelToken, ContentQuery, Entry, EntryKind, Location, Mask, Properties, SearchEncoding,
    SearchEvent, SearchKind, SearchQuery, Searcher,
};

/// 2023-11-14 22:13:20 UTC.
const T2023: u64 = 1_700_000_000;
const MIB: u64 = 1024 * 1024;

struct File {
    path: String,
    size: u64,
    modified: u64,
}

fn file(path: &str) -> File {
    File {
        path: path.to_owned(),
        size: 10,
        modified: T2023,
    }
}

fn sized(path: &str, size: u64) -> File {
    File { size, ..file(path) }
}

fn entry_of(file: &File) -> Entry {
    let path = PathBuf::from(&file.path);
    Entry {
        name: path.file_name().unwrap_or_default().to_os_string(),
        location: Location::local(&path),
        kind: EntryKind::File,
        size: Some(file.size),
        modified: Some(UNIX_EPOCH + Duration::from_secs(file.modified)),
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    }
}

fn step(mask: &str) -> RenameSpec {
    RenameSpec {
        mask: mask.into(),
        ..RenameSpec::default()
    }
}

fn search(search: &str, replace: &str) -> SearchReplace {
    SearchReplace {
        search: search.into(),
        replace: replace.into(),
        ..SearchReplace::default()
    }
}

/// New names (relative to the item's folder), or the error text.
fn run(files: &[File], steps: Vec<RenameSpec>, script: Option<&str>) -> Vec<String> {
    let entries: Vec<Entry> = files.iter().map(entry_of).collect();
    let pipeline = RenamePipeline {
        steps,
        script: script.map(str::to_owned),
    };
    let plan = RenamePlan::build_pipeline(&entries, &pipeline, &ScriptEngine::new());
    plan.items
        .iter()
        .map(|item| item.error.clone().unwrap_or_else(|| item.new_name()))
        .collect()
}

fn one(path: &str, spec: RenameSpec) -> String {
    run(&[file(path)], vec![spec], None).remove(0)
}

const DIR: &str = "/nonexistent-lcmd/Holiday";

fn at(name: &str) -> String {
    format!("{DIR}/{name}")
}

#[test]
fn doc_rename_counter_examples() {
    let files = [file(&at("IMG_0412.jpg")), file(&at("IMG_0413.jpg"))];
    assert_eq!(
        run(&files, vec![step("Holiday_[C]")], None),
        ["Holiday_001.jpg", "Holiday_002.jpg"]
    );
    let files = [file(&at("a.txt")), file(&at("b.txt"))];
    assert_eq!(
        run(&files, vec![step("[N]_[C10+5:3]")], None),
        ["a_010.txt", "b_015.txt"]
    );
    let spec = RenameSpec {
        counter: RenameCounter {
            start: 1,
            step: 1,
            digits: 2,
        },
        ..step("[N]_[C]")
    };
    assert_eq!(run(&files, vec![spec], None), ["a_01.txt", "b_02.txt"]);
    let letters = [file(&at("a.txt")), file(&at("b.txt")), file(&at("c.txt"))];
    assert_eq!(
        run(&letters, vec![step("[Caa]")], None),
        ["aa.txt", "ab.txt", "ac.txt"]
    );
    let countdown = RenameSpec {
        counter: RenameCounter {
            start: 10,
            step: -1,
            digits: 2,
        },
        ..step("[C]-[N]")
    };
    assert_eq!(run(&files, vec![countdown], None), ["10-a.txt", "09-b.txt"]);
}

#[test]
fn doc_rename_date_and_folder_examples() {
    assert_eq!(
        one(&at("report.pdf"), step("[YYYY]-[M]-[D]_[N]")),
        "2023-11-14_report.pdf"
    );
    assert_eq!(
        one(&at("report.pdf"), step("[N]_[YY][M][D]-[h].[m]")),
        "report_231114-22.13.pdf"
    );
    assert_eq!(one(&at("a.jpg"), step("[P]_[N]")), "Holiday_a.jpg");
    assert_eq!(
        one(
            "/nonexistent-lcmd/Photos/Holiday/a.jpg",
            step("[G]-[P]-[N]")
        ),
        "Photos-Holiday-a.jpg"
    );
    // The result uses the platform's separators.
    assert_eq!(
        one(&at("sunset.jpg"), step("[Y]/[M]/[N]")).replace('\\', "/"),
        "2023/11/sunset.jpg"
    );
}

#[test]
fn doc_rename_case_and_range_examples() {
    assert_eq!(one(&at("photo.jpg"), step("[U][N]-[n][E]")), "PHOTO-jpg");
    assert_eq!(
        one(&at("my holiday photo.jpg"), step("[F][N]")),
        "My Holiday Photo.jpg"
    );
    assert_eq!(
        one(
            &at("PHOTO.JPG"),
            RenameSpec {
                extension_mask: Some("[L][E]".into()),
                ..step("[N]")
            }
        ),
        "PHOTO.jpg"
    );
    assert_eq!(
        one(
            &at("My Photo.JPG"),
            RenameSpec {
                case: RenameCase::Lower,
                ..step("[N]")
            }
        ),
        "my photo.JPG"
    );
    assert_eq!(one(&at("holiday_001.jpg"), step("[N1-3]")), "hol.jpg");
    assert_eq!(one(&at("holiday_001.jpg"), step("[N-3-]")), "001.jpg");
    assert_eq!(one(&at("holiday_001.jpg"), step("[N5,3]")), "day.jpg");
    assert_eq!(
        one(&at("holiday_001.jpg"), step("x[N3-99]")),
        "xliday_001.jpg"
    );
}

#[test]
fn doc_rename_extension_examples() {
    assert_eq!(
        one(
            &at("notes.md"),
            RenameSpec {
                extension_mask: Some("txt".into()),
                ..step("[N]")
            }
        ),
        "notes.txt"
    );
    assert_eq!(
        one(
            &at("archive.tar.gz"),
            RenameSpec {
                extension_mask: Some("bak".into()),
                ..step("[N]")
            }
        ),
        "archive.tar.bak"
    );
    assert_eq!(
        one(
            &at("notes.md"),
            RenameSpec {
                extension_mode: ExtensionMode::Rename,
                ..step("[N]")
            }
        ),
        "notes"
    );
    assert_eq!(one(&at("README"), step("[N]-copy")), "README-copy");
}

#[test]
fn doc_rename_search_and_replace_examples() {
    let replace = |name: &str, spec: RenameSpec| one(&at(name), spec);
    assert_eq!(
        replace(
            "my holiday photo.jpg",
            RenameSpec {
                search_replace: Some(search(" ", "_")),
                ..step("[N]")
            }
        ),
        "my_holiday_photo.jpg"
    );
    assert_eq!(
        replace(
            "Müller_für.txt",
            RenameSpec {
                search_replace: Some(search("ä|ö|ü", "ae|oe|ue")),
                ..step("[N]")
            }
        ),
        "Mueller_fuer.txt"
    );
    assert_eq!(
        replace(
            "IMG_2023.jpg",
            RenameSpec {
                search_replace: Some(search("IMG_*", "Photo_")),
                ..step("[N]")
            }
        ),
        "Photo_.jpg"
    );
    assert_eq!(
        replace(
            "a-b-c.txt",
            RenameSpec {
                search_replace: Some(search("-", "_")),
                first_only: true,
                ..step("[N]")
            }
        ),
        "a_b-c.txt"
    );
    assert_eq!(
        replace(
            "a-b-c.txt",
            RenameSpec {
                search_replace: Some(search("-", "_")),
                ..step("[N]")
            }
        ),
        "a_b_c.txt"
    );
    let regex = |search_text: &str, replace_text: &str| RenameSpec {
        search_replace: Some(SearchReplace {
            search: search_text.into(),
            replace: replace_text.into(),
            regex: true,
            case_sensitive: false,
        }),
        ..step("[N]")
    };
    assert_eq!(
        replace(
            "IMG_20231114_221320.jpg",
            regex(
                r"^IMG_(\d{4})(\d{2})(\d{2})_(\d{2})(\d{2})(\d{2})$",
                "$1-$2-$3 ${4}.$5.$6"
            )
        ),
        "2023-11-14 22.13.20.jpg"
    );
    assert_eq!(
        replace("Artist - Title.mp3", regex(r"^(.*?) - (.*)$", "$2 - $1")),
        "Title - Artist.mp3"
    );
    assert_eq!(
        replace("report (1).txt", regex(r"\s*\((\d+)\)$", "_$1")),
        "report_1.txt"
    );
    assert_eq!(
        replace("track 7.mp3", regex(r"(\d+)", "${1}0")),
        "track 70.mp3"
    );
    assert_eq!(
        replace(
            "IMG_0001.jpg",
            RenameSpec {
                search_replace: Some(search("", "holiday")),
                substitute: true,
                ..step("[N]")
            }
        ),
        "holiday.jpg"
    );
    assert_eq!(
        replace(
            "notes.TXT",
            RenameSpec {
                search_replace: Some(search("txt", "md")),
                search_extension: true,
                ..step("[N]")
            }
        ),
        "notes.md"
    );
}

#[test]
fn doc_rename_two_steps_example() {
    let first = RenameSpec {
        search_replace: Some(search(" ", "_")),
        ..step("[N]")
    };
    let second = RenameSpec {
        case: RenameCase::Lower,
        ..step("[N]")
    };
    assert_eq!(
        run(&[file(&at("My Photo.JPG"))], vec![first, second], None),
        ["my_photo.JPG"]
    );
}

#[test]
fn doc_rename_expression_examples() {
    let counter = RenameSpec {
        counter: RenameCounter {
            start: 7,
            step: 1,
            digits: 3,
        },
        ..step("[=pad_left(counter, 4, '0')]_[N]")
    };
    assert_eq!(one(&at("holiday.jpg"), counter), "0007_holiday.jpg");
    assert_eq!(
        one(
            &at("report.pdf"),
            step(r#"[=format(modified, "%Y%m%d")]_[N]"#)
        ),
        "20231114_report.pdf"
    );
    assert_eq!(
        run(
            &[sized(&at("a.jpg"), 2 * MIB), sized(&at("b.jpg"), 10)],
            vec![step(r#"[=if size > 1048576 { "big_" } else { "" }][N]"#)],
            None
        ),
        ["big_a.jpg", "b.jpg"]
    );
    assert_eq!(
        run(
            &[file(&at("a.jpg")), file(&at("b.jpg")), file(&at("c.jpg"))],
            vec![step(r#"[=["a", "b"][index % 2]]-[N]"#)],
            None
        ),
        ["a-a.jpg", "b-b.jpg", "a-c.jpg"]
    );
    assert_eq!(
        one(&at("Report Final.pdf"), step("[=stem(name).to_upper()]")),
        "REPORT FINAL.pdf"
    );
    assert_eq!(
        one(&at("photo.jpg"), step("[=stem(original)]_copy")),
        "photo_copy.jpg"
    );
}

#[test]
fn doc_rename_script_examples() {
    let files: Vec<File> = (0..10).map(|n| file(&at(&format!("f{n}.jpg")))).collect();
    let numbering = r#"// number the files, upper-case the extension
let base = stem(name);
let suffix = if ext == () { "" } else { "." + ext.to_upper() };
base + "_" + pad_left(index + 1, count.to_string().len(), '0') + suffix"#;
    let names = run(&files, vec![step("[N]")], Some(numbering));
    assert_eq!(names[0], "f0_01.JPG");
    assert_eq!(names[9], "f9_10.JPG");

    assert_eq!(
        run(
            &[file(&at("photo.jpg"))],
            vec![step("[N]")],
            Some("name.to_upper()")
        ),
        ["PHOTO.JPG"]
    );
    let big = r#"if size > 1048576 { stem(name) + " (large)." + ext }"#;
    assert_eq!(
        run(
            &[sized(&at("movie.mp4"), 2 * MIB), sized(&at("note.txt"), 10)],
            vec![step("[N]")],
            Some(big)
        ),
        ["movie (large).mp4", "note.txt"]
    );
    let date_prefix = r#"format(modified, "%Y-%m-%d") + " " + name"#;
    assert_eq!(
        run(
            &[file(&at("report.pdf"))],
            vec![step("[N]")],
            Some(date_prefix)
        ),
        ["2023-11-14 report.pdf"]
    );
    let strip = r#"let n = name; n.replace("copy of ", ""); n.trim(); n"#;
    assert_eq!(
        run(
            &[file(&at("copy of notes.txt"))],
            vec![step("[N]")],
            Some(strip)
        ),
        ["notes.txt"]
    );
    let position = r#"let words = stem(name).split(" "); words[words.len() - 1] + "." + ext"#;
    assert_eq!(
        run(
            &[file(&at("final report.txt"))],
            vec![step("[N]")],
            Some(position)
        ),
        ["report.txt"]
    );
}

fn render(template: &str, path: &str, size: u64, modified: u64) -> String {
    let entry = entry_of(&File {
        path: path.to_owned(),
        size,
        modified,
    });
    Template::compile(&ScriptEngine::new(), template)
        .unwrap_or_else(|error| panic!("{template}: {error}"))
        .render(&entry)
        .unwrap_or_else(|error| panic!("{template}: {error}"))
}

fn cell(template: &str) -> String {
    render(template, "/x/report.final.pdf", 1_500_000, T2023)
}

#[test]
fn doc_scripting_cookbook_templates() {
    assert_eq!(cell("{name}"), "report.final.pdf");
    assert_eq!(cell("{fmt_size(size)}"), "1.43 MiB");
    assert_eq!(cell("{fmt_size_si(size)}"), "1.50 MB");
    assert_eq!(cell("{size / 1024} KiB"), "1464 KiB");
    assert_eq!(
        cell("{size / 1000000}.{(size % 1000000) / 100000} MB"),
        "1.5 MB"
    );
    assert_eq!(
        cell(r#"{format(modified, "%d.%m.%Y %H:%M")}"#),
        "14.11.2023 22:13"
    );
    assert_eq!(
        cell(r#"{modified.format("%A, %B %e")}"#),
        "Tuesday, November 14"
    );
    assert_eq!(
        cell("{(time(1_700_864_000) - modified) / 86400} days"),
        "10 days"
    );
    assert_eq!(
        cell(
            r#"{if size > 1048576 { "large" } else if size > 10240 { "medium" } else { "small" }}"#
        ),
        "large"
    );
    assert_eq!(cell("{stem(name)}"), "report.final");
    assert_eq!(cell("{ext.to_upper()}"), "PDF");
    assert_eq!(cell("{name.len()} characters"), "16 characters");
    assert_eq!(
        render(
            r#"{ let n = name; n.replace("_", " "); n }"#,
            "/x/my_file.txt",
            1,
            T2023
        ),
        "my file.txt"
    );
    assert_eq!(cell(r"{name.sub_string(0, 6)}"), "report");
    assert_eq!(cell("{pad_left(size / 1024, 8)}"), "    1464");
    assert_eq!(cell("{pad_left(7, 3, '0')}"), "007");
    assert_eq!(cell("{{{name}}}"), "{report.final.pdf}");
    assert_eq!(
        cell(
            r#"{if name.ends_with(".pdf") || name.ends_with(".epub") { "document" } else { "other" }}"#
        ),
        "document"
    );
    assert_eq!(
        cell("{`${name} (${size} bytes)`}"),
        "report.final.pdf (1500000 bytes)"
    );
    assert_eq!(
        cell(r#"{switch ext { "pdf" => "PDF document", "txt" => "Text", _ => "Other" }}"#),
        "PDF document"
    );
    assert_eq!(cell(r#"{if hidden { "hidden" } else { "" }}"#), "");
    assert_eq!(
        cell("{ let kib = size / 1024; kib + \" KiB\" }"),
        "1464 KiB"
    );
    assert_eq!(
        render("{ext}|", "/x/Makefile", 1, T2023),
        "|",
        "no extension gives empty text"
    );
    assert_eq!(
        cell(r#"{entry["unix.uid"] == () }"#),
        "true",
        "a missing property is ()"
    );
}

fn temp_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (path, content) in [
        ("src/main.rs", "fn main() { // TODO: arguments\n}\n"),
        ("src/lib.rs", "pub fn done() {}\n"),
        ("target/debug/build.log", "TODO: generated\n"),
        ("notes/todo.txt", "Todo: buy milk\n"),
        ("notes/Report.PDF", "%PDF-1.4 fake"),
        ("notes/draft.txt", "nothing here\n"),
        ("notes/empty.txt", ""),
        (".config/settings.ini", "TODO=1\n"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    // Dotfiles are hidden by their name on Unix, by the attribute on Windows.
    if cfg!(windows) {
        let status = std::process::Command::new("attrib")
            .arg("+h")
            .arg(root.join(".config"))
            .status()
            .unwrap();
        assert!(status.success());
    }
    dir
}

fn find(dir: &tempfile::TempDir, edit: impl FnOnce(&mut SearchQuery)) -> Vec<String> {
    let mut query = SearchQuery {
        roots: vec![Location::local(dir.path())],
        ..SearchQuery::default()
    };
    edit(&mut query);
    let mut hits = Vec::new();
    Searcher
        .search(&query, &CancelToken::default(), |event| {
            if let SearchEvent::Hit(hit) = event {
                hits.push(
                    hit.location
                        .to_string()
                        .strip_prefix(&dir.path().to_string_lossy().into_owned())
                        .unwrap_or_default()
                        // Forward slashes on every platform.
                        .replace('\\', "/")
                        .trim_start_matches('/')
                        .to_owned(),
                );
            }
        })
        .unwrap();
    hits.sort();
    hits
}

fn text(needle: &str, case_sensitive: bool, whole_word: bool) -> Option<ContentQuery> {
    Some(ContentQuery::Text {
        needle: needle.into(),
        case_sensitive,
        whole_word,
        encoding: SearchEncoding::Auto,
    })
}

#[test]
fn doc_search_recipes() {
    let dir = temp_tree();
    // Recipe: all PDFs (the name mask ignores case in the form).
    assert_eq!(
        find(&dir, |q| q.name_mask = Mask::parse("(?i)*.pdf").unwrap()),
        ["notes/Report.PDF"]
    );
    // Recipe: several masks.
    assert_eq!(
        find(&dir, |q| {
            q.name_mask = Mask::parse("(?i)*.rs;*.ini").unwrap();
            q.attrs.kind = SearchKind::Files;
        }),
        [".config/settings.ini", "src/lib.rs", "src/main.rs"]
    );
    // Recipe: TODO in files, but not in target/ (excluded names prune folders).
    assert_eq!(
        find(&dir, |q| {
            q.content = text("todo", false, false);
            q.exclude = vec![Mask::parse("(?i)target").unwrap()];
            q.attrs.kind = SearchKind::Files;
        }),
        [".config/settings.ini", "notes/todo.txt", "src/main.rs"]
    );
    // Match case turns "Todo" into an exact word.
    assert_eq!(
        find(&dir, |q| q.content = text("Todo", true, false)),
        ["notes/todo.txt"]
    );
    // Recipe: whole word.
    assert_eq!(
        find(&dir, |q| q.content = text("done", false, true)),
        ["src/lib.rs"]
    );
    assert!(find(&dir, |q| q.content = text("don", false, true)).is_empty());
    // Recipe: hidden entries (only the entry's own name counts; the search
    // root itself, a temporary folder named `.tmp…`, is dropped here).
    assert_eq!(
        find(&dir, |q| {
            q.attrs.hidden = Some(true);
            q.attrs.kind = SearchKind::Directories;
            q.max_depth = Some(1);
        })
        .into_iter()
        .filter(|path| !path.is_empty())
        .collect::<Vec<_>>(),
        [".config"]
    );
    // Recipe: depth 1 lists only the top level.
    assert_eq!(
        find(&dir, |q| {
            q.max_depth = Some(1);
            q.attrs.kind = SearchKind::Directories;
        }),
        ["", ".config", "notes", "src", "target"]
    );
    // Recipe: regular expression on content.
    assert_eq!(
        find(&dir, |q| {
            q.content = Some(ContentQuery::Regex {
                pattern: r"TODO:\s+\w+".into(),
                case_sensitive: true,
                whole_word: false,
                encoding: SearchEncoding::Auto,
            });
            q.exclude = vec![Mask::parse("target").unwrap()];
        }),
        ["src/main.rs"]
    );
    // Recipe: size filter (bytes).
    assert_eq!(
        find(&dir, |q| {
            q.size.min = Some(30);
            q.attrs.kind = SearchKind::Files;
        }),
        ["src/main.rs"]
    );
}

#[test]
fn doc_rename_preset_example() {
    let config: lcmd_core::Config = toml::from_str(
        r#"
[[rename.presets]]
name = "Photos"

[[rename.presets.steps]]
mask = "[YYYY]-[M]-[D]_[C]"
counter_start = 1
counter_step = 1
counter_digits = 3
"#,
    )
    .unwrap();
    let pipeline = config.rename.load_preset("Photos").unwrap();
    let entries = [
        entry_of(&file(&at("IMG_0412.jpg"))),
        entry_of(&file(&at("IMG_0413.jpg"))),
    ];
    let plan = RenamePlan::build_pipeline(&entries, &pipeline, &ScriptEngine::new());
    let names: Vec<_> = plan
        .items
        .iter()
        .map(lcmd_core::RenameItem::new_name)
        .collect();
    assert_eq!(names, ["2023-11-14_001.jpg", "2023-11-14_002.jpg"]);
}

#[test]
fn doc_rename_preset_with_saved_script() {
    // The configuration example of MULTI_RENAME.md ("Presets and scripts").
    let config: lcmd_core::Config = toml::from_str(
        r#"
[[rename.scripts]]
name = "Shout"
source = 'name.to_upper()'

[[rename.presets]]
name = "Photos"
script_name = "Shout"

[[rename.presets.steps]]
mask = "[Y][M][D]_[C]"
counter_start = 1
counter_step = 1
counter_digits = 3
case = "keep"
"#,
    )
    .unwrap();
    let pipeline = config.rename.load_preset("Photos").unwrap();
    let entries = [entry_of(&file(&at("a.jpg")))];
    let plan = RenamePlan::build_pipeline(&entries, &pipeline, &ScriptEngine::new());
    assert_eq!(plan.items[0].new_name(), "20231114_001.JPG");
}

#[test]
fn doc_scripting_cookbook_edge_cases() {
    let engine = ScriptEngine::new();
    assert_eq!(cell("{size} bytes"), "1500000 bytes");
    assert_eq!(cell(r#"{format(modified, "%Y")}"#), "2023");
    assert_eq!(cell("{modified}"), "2023-11-14 22:13:20");
    assert_eq!(render("{ext.to_upper()}", "/x/report.pdf", 1, T2023), "PDF");
    assert_eq!(
        render(
            r#"{switch ext { "pdf" => "PDF document", "txt" => "Text", _ => "Other" }}"#,
            "/x/Makefile",
            1,
            T2023
        ),
        "Other"
    );
    assert_eq!(cell("{pad_left(size / 1024, 8)}"), "    1464");
    // A folder without a calculated size: the size is (), arithmetic fails and
    // the cell stays empty; the size classes compare () with a number.
    let folder = Entry {
        kind: EntryKind::Dir,
        size: None,
        ..entry_of(&file("/x/folder"))
    };
    let render_for = |template: &str| {
        Template::compile(&engine, template)
            .unwrap()
            .render(&folder)
    };
    assert!(render_for("{size / 1024} KiB").is_err());
    assert_eq!(
        render_for(
            r#"{if size > 1048576 { "large" } else if size > 10240 { "medium" } else { "small" }}"#
        )
        .unwrap(),
        "small"
    );
    assert_eq!(render_for("{fmt_size(size)}").unwrap(), "");
    assert_eq!(
        render_for(r#"{if is_dir { "" } else { fmt_size(size) }}"#).unwrap(),
        ""
    );
}

#[test]
fn doc_search_more_recipes() {
    let dir = temp_tree();
    // Recipe: empty files (maximum size 0).
    assert_eq!(
        find(&dir, |q| {
            q.size.max = Some(0);
            q.attrs.kind = SearchKind::Files;
        }),
        ["notes/empty.txt"]
    );
    // Recipe: find PDFs by their first bytes, whatever they are called.
    assert_eq!(
        find(&dir, |q| {
            q.content = Some(ContentQuery::Hex {
                pattern: "25 50 44 46".into(),
            });
        }),
        ["notes/Report.PDF"]
    );
    // Recipe: a regular expression for the name, anchored at both ends.
    let form_query = |pattern: &str| {
        find(&dir, |q| {
            q.name_mask = lcmd_core::Pattern::regex(pattern).compile().unwrap();
        })
    };
    assert_eq!(
        form_query(r"^(main|lib)\.rs$"),
        ["src/lib.rs", "src/main.rs"]
    );
    // Without anchors a regular expression matches anywhere in the name.
    assert_eq!(form_query("todo"), ["notes/todo.txt"]);
    // Recipe: folders only.
    assert_eq!(
        find(&dir, |q| {
            q.attrs.kind = SearchKind::Directories;
            q.name_mask = Mask::parse("n*").unwrap();
        }),
        ["notes"]
    );
}

#[test]
fn doc_name_masks() {
    let mask = |text: &str| {
        lcmd_core::Pattern {
            case_sensitive: false,
            ..lcmd_core::Pattern::glob(text)
        }
        .compile()
        .unwrap()
    };
    assert!(mask("*.pdf").matches("REPORT.PDF"));
    assert!(mask("*.rs;*.toml").matches("Cargo.toml"));
    assert!(mask("report?.txt").matches("report1.txt"));
    assert!(!mask("report?.txt").matches("report10.txt"));
    assert!(mask("IMG_[0-9][0-9][0-9][0-9].jpg").matches("IMG_0412.jpg"));
    assert!(!mask("IMG_[0-9][0-9][0-9][0-9].jpg").matches("IMG_12.jpg"));
    assert!(mask("[!.]*").matches("visible"));
    assert!(!mask("[!.]*").matches(".hidden"));
    let logs = mask("*.log;|debug*");
    assert!(logs.matches("app.log"));
    assert!(!logs.matches("debug.log"));
    assert!(mask("report").matches("report"));
    assert!(!mask("report").matches("report.txt"));
    assert!(mask("*.tmp;*.bak;~*").matches("~lock"));
    let regex = |text: &str| lcmd_core::Pattern::regex(text).compile().unwrap();
    assert!(regex(r"^IMG_\d{4}\.(jpe?g)$").matches("IMG_0412.jpg"));
    assert!(!regex(r"^IMG_\d{4}\.(jpe?g)$").matches("IMG_12.jpg"));
    assert!(regex(r"\.(tar\.gz|tgz)$").matches("backup.tar.gz"));
    assert!(regex("todo").matches("my_todo_list.md"));
}

/// The first fenced `toml` block of `text` that contains `marker`.
fn toml_block<'a>(text: &'a str, marker: &str) -> &'a str {
    text.split("```toml\n")
        .skip(1)
        .filter_map(|part| part.split("```").next())
        .find(|block| block.contains(marker))
        .unwrap_or_else(|| panic!("no toml block with {marker}"))
}

/// Merges `from` into `into`, table by table.
fn merge(into: &mut toml::Table, from: toml::Table) {
    for (key, value) in from {
        match (into.get_mut(&key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(more)) => {
                merge(existing, more);
            }
            (_, value) => {
                into.insert(key, value);
            }
        }
    }
}

#[test]
fn doc_configuration_example_parses() {
    let guide = include_str!("../../../docs/guide/customization.md");
    // The example is shown as one block per file of the configuration folder.
    let mut document = toml::Table::new();
    for name in ["settings.toml", "desktop.toml", "machine.toml"] {
        let block = toml_block(guide, &format!("# ~/.config/lcmd/{name}"));
        merge(&mut document, toml::from_str(block).unwrap());
    }
    let config: lcmd_core::Config = toml::Value::Table(document).try_into().unwrap();
    // Nothing in the example may be an unknown key.
    assert!(config.extra.is_empty(), "{:?}", config.extra);
    assert!(config.general.extra.is_empty());
    assert!(config.appearance.extra.is_empty());
    assert!(config.file_ops.extra.is_empty());
    assert!(config.terminal.extra.is_empty());
    assert_eq!(config.general.date_format, "%d.%m.%Y %H:%M");
    assert_eq!(config.appearance.theme, "dark");
    assert_eq!(config.terminal.shell, "/usr/bin/fish");
    assert_ne!(
        config.general.size_units,
        lcmd_core::GeneralConfig::default().size_units
    );
    assert_eq!(config.keymap.bindings["file.search"].len(), 2);
    assert_eq!(config.toolbar.len(), 9);
    assert_eq!(config.associations[0].mask, "*.md");
    assert_eq!(config.color_rules[0].css_class, "entry-color-warning");
    let columns = lcmd_core::CustomColumns::build(&ScriptEngine::new(), &config.custom_columns);
    assert!(columns.problems().is_empty());
    assert!(columns.get("kib").unwrap().error().is_none());
    assert_eq!(config.view_modes[0].columns[1].id, "custom:kib");
    // Every key of the example is a known command and every accelerator parses.
    for (command, keys) in &config.keymap.bindings {
        assert!(!command.is_empty());
        for key in keys {
            lcmd_core::Accelerator::parse(key).unwrap();
        }
    }
}

#[test]
fn doc_color_rule_and_fonts_examples_parse() {
    let guide = include_str!("../../../docs/guide/customization.md");
    let block = toml_block(guide, "entry-color-accent");
    let config: lcmd_core::Config = toml::from_str(block).unwrap();
    assert_eq!(config.color_rules.len(), 2);
    for rule in &config.color_rules {
        lcmd_core::Mask::parse(&rule.mask).unwrap();
    }
    let block = toml_block(guide, "[appearance.fonts]");
    let config: lcmd_core::Config = toml::from_str(block).unwrap();
    assert_eq!(config.appearance.fonts.file_list.family, "DejaVu Sans");
    assert!(config.appearance.fonts.extra.is_empty());
}

#[test]
fn doc_custom_column_table_templates() {
    let entry = Entry {
        attrs: Attrs {
            unix_mode: Some(0o100_644),
            uid: Some(1000),
            gid: Some(100),
            ..Attrs::default()
        },
        ..entry_of(&File {
            path: "/x/report.final.pdf".into(),
            size: 1_500_000,
            modified: T2023,
        })
    };
    let engine = ScriptEngine::new();
    let render = |template: &str| Template::compile(&engine, template).unwrap().render(&entry);
    for (template, expected) in [
        ("{fmt_size(size)}", "1.43 MiB"),
        (r#"{format(modified, "%d.%m.%Y")}"#, "14.11.2023"),
        ("{ext.to_upper()}", "PDF"),
        (r#"{entry["unix.uid"]}:{entry["unix.gid"]}"#, "1000:100"),
        (r#"{mode_string(entry["unix.mode"])}"#, "-rw-r--r--"),
        (
            r#"{if size > 1048576 { "large" } else { "small" }}"#,
            "large",
        ),
        (
            r#"{switch ext { "pdf" => "document", "jpg" => "picture", _ => "other" }}"#,
            "document",
        ),
        ("{size / 1024}", "1464"),
    ] {
        assert_eq!(render(template).unwrap(), expected, "{template}");
    }
}

#[test]
fn doc_every_toml_example_is_a_valid_configuration() {
    let pages = [
        include_str!("../../../docs/guide/customization.md"),
        include_str!("../../../docs/guide/archives.md"),
        include_str!("../../../docs/guide/terminal.md"),
        include_str!("../../../docs/guide/network.md"),
        include_str!("../../../docs/guide/search.md"),
        include_str!("../../../docs/MULTI_RENAME.md"),
        include_str!("../../../docs/SCRIPTING.md"),
    ];
    let mut blocks = 0;
    for page in pages {
        for part in page.split("```toml\n").skip(1) {
            let block = part.split("```").next().unwrap();
            let config: lcmd_core::Config =
                toml::from_str(block).unwrap_or_else(|error| panic!("{block}\n{error}"));
            assert!(config.extra.is_empty(), "{block}: {:?}", config.extra);
            assert!(config.archives.extra.is_empty(), "{block}");
            assert!(config.terminal.extra.is_empty(), "{block}");
            assert!(config.general.extra.is_empty(), "{block}");
            let columns =
                lcmd_core::CustomColumns::build(&ScriptEngine::new(), &config.custom_columns);
            assert!(columns.problems().is_empty(), "{block}");
            assert!(columns.iter().all(|column| column.error().is_none()));
            blocks += 1;
        }
    }
    assert!(blocks >= 8, "{blocks}");
}

#[test]
fn doc_rename_media_examples() {
    let dir = tempfile::tempdir().expect("tempdir");
    let engine = ScriptEngine::new();
    for (name, bytes, preset, expected) in [
        (
            "IMG_0412.jpg",
            media_files::jpeg(Some("2024:05:06 07:08:09"), "Maker", "Model"),
            "photos by date taken",
            "2024-05-06 07.08.09.jpg",
        ),
        (
            "a.flac",
            media_files::flac(&["TITLE=Morning", "TRACKNUMBER=3"]),
            "music as track - title",
            "03 - Morning.flac",
        ),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, bytes).expect("write");
        let entries = [Entry {
            name: name.into(),
            location: Location::local(&path),
            kind: EntryKind::File,
            size: Some(1),
            modified: Some(UNIX_EPOCH),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: Properties::default(),
        }];
        let preset = lcmd_core::rename::sample_presets()
            .into_iter()
            .find(|sample| sample.name.ends_with(preset))
            .expect("a sample preset");
        let pipeline = RenamePipeline {
            steps: preset.steps.iter().map(RenameSpec::from).collect(),
            script: None,
        };
        let compiled = pipeline.compile(&engine).expect("compiles");
        let mut media = MediaCache::default();
        media.extend(read_media_batch(
            &entries,
            &CancelToken::default(),
            &AtomicUsize::new(0),
        ));
        let registry = lcmd_core::VfsRegistry::default();
        let plan = RenamePlan::build_compiled_media(
            &entries,
            &compiled,
            &|location| registry.info(location),
            &media,
        );
        assert_eq!(plan.items[0].new_name(), expected);
    }
}
