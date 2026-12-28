use std::fmt::Write as _;
use std::time::{Duration, Instant};

use proptest::prelude::*;

use super::*;

fn document(text: &str) -> Document {
    parse(text, false, &CancelToken::default()).unwrap()
}

fn plain(runs: &Inline) -> String {
    runs.iter().map(|run| run.text.as_str()).collect()
}

/// One line a block: quote and indent depth, marker, kind and text.
fn outline(text: &str) -> Vec<String> {
    document(text)
        .blocks
        .iter()
        .map(|block| {
            let mut line = String::new();
            line.push_str(&">".repeat(block.quote.into()));
            line.push_str(&".".repeat(block.indent.into()));
            match block.marker {
                Some(Marker::Bullet) => line.push_str("* "),
                Some(Marker::Number(number)) => write!(line, "{number}. ").unwrap(),
                Some(Marker::Task(done)) => line.push_str(if done { "[x] " } else { "[ ] " }),
                Some(Marker::Footnote(number)) => write!(line, "^{number} ").unwrap(),
                None => {}
            }
            match &block.kind {
                BlockKind::Paragraph(runs) => write!(line, "p {}", plain(runs)),
                BlockKind::Heading { level, text } => write!(line, "h{level} {}", plain(text)),
                BlockKind::Code { text, .. } => write!(line, "code {text:?}"),
                BlockKind::Row { cells, header, .. } => write!(
                    line,
                    "{} {}",
                    if *header { "head" } else { "row" },
                    cells.iter().map(plain).collect::<Vec<_>>().join("|")
                ),
                BlockKind::Rule => write!(line, "rule"),
                BlockKind::Picture { target, alt, .. } => write!(line, "picture {target} {alt}"),
                BlockKind::Html(html) => write!(line, "html {html:?}"),
            }
            .unwrap();
            line
        })
        .collect()
}

#[test]
fn blocks_of_every_kind() {
    let table: &[(&str, &[&str])] = &[
        ("# A\n\nb *c*\nd", &["h1 A", "p b c d"]),
        ("Title\n---\n", &["h2 Title"]),
        ("a  \nb", &["p a\nb"]),
        (
            "- a\n- b\n  - c\n\n3. d\n4. e",
            &[".* p a", ".* p b", "..* p c", ".3. p d", ".4. p e"],
        ),
        (
            "- [ ] a\n- [x] b\n\n- [ ] c",
            &[".[ ] p a", ".[x] p b", ".[ ] p c"],
        ),
        ("- - a", &[".* p ", "..* p a"]),
        ("-\n- b", &[".* p ", ".* p b"]),
        ("> a\n> > b\n> - c", &[">p a", ">>p b", ">.* p c"]),
        (
            "```rust\nfn a() {}\n\nb\n```",
            &["code \"fn a() {}\\n\\nb\""],
        ),
        ("    x\n    y\n", &["code \"x\\ny\""]),
        ("a\n\n---\n\nb", &["p a", "rule", "p b"]),
        (
            "|a|b|\n|-|:-:|\n|c|\n|d|e|f|",
            &["head a|b", "row c|", "row d|e"],
        ),
        (
            "a[^x] b\n\n[^x]: note\n\nc",
            &["p a[1] b", "p c", "rule", ".^1 p note"],
        ),
        (
            "<div>\n<!-- gone -->\nx\n</div>",
            &["html \"<div>\\n\\nx\\n</div>\""],
        ),
        ("<!-- a\nb -->\n\nc <!-- d --> e", &["p c  e"]),
        ("a <b>x</b>", &["p a <b>x</b>"]),
        ("---\ntitle: x\n---\n\ny", &["code \"title: x\"", "p y"]),
        (
            "a ![alt](i/a.png) b",
            &["p a ", "picture i/a.png alt", "p  b"],
        ),
        ("![x](http://a.org/a.png)", &["p [x (picture not loaded)]"]),
        ("![](../a.png)", &["p [picture (picture not loaded)]"]),
        ("# ![x](a.png)", &["h1 [x (picture not loaded)]"]),
        ("", &[]),
    ];
    for (source, expected) in table {
        assert_eq!(outline(source), *expected, "{source:?}");
    }
}

#[test]
fn styles_links_and_source_lines() {
    let found = document("*a* **b** ~~c~~ `d` [e](http://x.org \"t\") <f@x.org>");
    let BlockKind::Paragraph(runs) = &found.blocks[0].kind else {
        panic!("paragraph");
    };
    let styles: Vec<(&str, u8, Option<&str>)> = runs
        .iter()
        .filter(|run| run.text != " ")
        .map(|run| (run.text.as_str(), run.style, run.link.as_deref()))
        .collect();
    assert_eq!(
        styles,
        [
            ("a", style::EMPHASIS, None),
            ("b", style::STRONG, None),
            ("c", style::STRIKE, None),
            ("d", style::CODE, None),
            ("e", 0, Some("http://x.org")),
            ("f@x.org", 0, Some("mailto:f@x.org")),
        ]
    );
    let found = document("# One\n\ntext\n\n## One\n\n### Two: `b`, ż!\n\n[^a]\n\n[^a]: n\n");
    let lines: Vec<u32> = found.blocks.iter().map(|block| block.line).collect();
    assert_eq!(lines, [0, 2, 4, 6, 8, 10, 10]);
    assert_eq!(found.anchors["one"], 0);
    assert_eq!(found.anchors["one-1"], 2);
    assert_eq!(found.anchors["two-b-ż"], 3);
    assert_eq!(found.anchors["footnote-1"], 6);
    assert_eq!(found.block_at_line(0), 0);
    assert_eq!(found.block_at_line(3), 1);
    assert_eq!(found.block_at_line(7), 3);
    assert_eq!(found.block_at_line(1000), 5);
}

#[test]
fn code_of_a_known_language_is_coloured_across_pieces() {
    let mut source = String::from("```rust\n/* open\n");
    source.push_str(&"still a comment\n".repeat(100));
    source.push_str("*/\n```\n");
    let found = document(&source);
    assert!(found.blocks.len() > 1, "split into pieces");
    for (index, block) in found.blocks.iter().enumerate() {
        let BlockKind::Code { text, spans, .. } = &block.kind else {
            panic!("code");
        };
        assert_eq!(block.joined, index > 0);
        assert_ne!(spans.len(), 0);
        for span in spans {
            assert!(text.is_char_boundary(span.start as usize));
            assert!(text.is_char_boundary(span.end as usize));
        }
    }
    let BlockKind::Code { text, .. } = &found.blocks[1].kind else {
        panic!("code");
    };
    let line = found.blocks[1].line as usize;
    assert_eq!(source.lines().nth(line), text.lines().next());
}

#[test]
fn long_paragraphs_continue_in_further_blocks() {
    for source in [
        "word ".repeat(10_000),
        "x".repeat(50_000),
        "ż".repeat(30_000),
        "*a* ".repeat(5_000),
    ] {
        let found = document(&source);
        assert!(found.blocks.len() > 4);
        let mut whole = String::new();
        for (index, block) in found.blocks.iter().enumerate() {
            let BlockKind::Paragraph(runs) = &block.kind else {
                panic!("paragraph");
            };
            assert_eq!(block.joined, index > 0);
            assert!(plain(runs).len() <= PIECE_BYTES);
            assert!(runs.len() <= PIECE_RUNS);
            whole.push_str(&plain(runs));
        }
        assert_eq!(whole.trim_end(), source.replace('*', "").trim_end());
    }
}

#[test]
fn what_is_cut_is_said() {
    let cuts = |source: &str| document(source).cuts;
    assert_eq!(cuts("a"), []);
    assert_eq!(cuts(&format!("{}a", "> ".repeat(64))), []);
    assert_eq!(cuts(&format!("a\n\n{}b", "> ".repeat(65))), [Cut::Nesting]);
    assert_eq!(cuts(&format!("{}a", "- ".repeat(65))), [Cut::Nesting]);
    assert_eq!(cuts(&format!("{}a", "1. ".repeat(65))), [Cut::Nesting]);
    assert_eq!(cuts(&format!("{}a", "[^a]: ".repeat(65))), [Cut::Nesting]);
    assert_eq!(cuts(&format!("{}- a", " ".repeat(200))), [Cut::Nesting]);
    // Rules and indented code are no nesting.
    assert_eq!(cuts(&"-".repeat(1000)), []);
    assert_eq!(cuts(&"- ".repeat(1000)), []);
    assert_eq!(cuts(&"* ".repeat(1000)), []);
    assert_eq!(cuts(&format!("{}a", " ".repeat(1000))), []);
    assert_eq!(
        outline(&format!("a\n\n{}b", "> ".repeat(65))),
        ["p a"],
        "the text ends before"
    );
    let found = document(&"a\n\n".repeat(MAX_BLOCKS + 10));
    assert_eq!(found.cuts, [Cut::Length]);
    assert_eq!(found.blocks.len(), MAX_BLOCKS);
    let wide = format!("{}|\n{}|\n", "|a".repeat(40), "|-".repeat(40));
    let found = document(&wide);
    assert_eq!(found.cuts, [Cut::Table]);
    let BlockKind::Row { cells, columns, .. } = &found.blocks[0].kind else {
        panic!("row");
    };
    assert_eq!(
        (cells.len(), columns.widths.len()),
        (MAX_COLUMNS, MAX_COLUMNS)
    );
    let tall = format!("|a|b|\n|-|-|\n{}", "|c|d|\n".repeat(MAX_CELLS));
    let found = document(&tall);
    assert_eq!(found.cuts, [Cut::Table]);
    assert_eq!(found.blocks.len(), MAX_CELLS / 2);
    assert_eq!(
        parse("a", true, &CancelToken::default()).unwrap().cuts,
        [Cut::Size]
    );
}

#[test]
fn a_cancelled_parse_gives_nothing() {
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(parse("a", false, &cancel).is_none());
}

/// Every pathological document of the largest size read is done in a bounded
/// time (generous: the tests are built without optimisation).
#[test]
fn pathological_documents_are_parsed_in_bounded_time() {
    let size = usize::try_from(MAX_SOURCE_BYTES).unwrap();
    let fill = |unit: &str| unit.repeat(size / unit.len());
    let deep = format!("{}\n{}", "> ".repeat(MAX_NESTING), "a\n".repeat(size / 4));
    let long_target = format!(
        "[r]: http://x.org/{}\n\n{}",
        "y".repeat(2000),
        "[a][r] ".repeat(100_000)
    );
    let inputs = [
        ("stars", fill("*")),
        ("spaced stars", fill("a* ")),
        ("underscores", fill("_a ")),
        ("brackets", fill("[")),
        ("pictures", fill("![")),
        ("links", fill("[a](")),
        ("parentheses", fill("[a](((")),
        ("backticks", fill("` a ")),
        ("angles", fill("<a ")),
        ("comments", fill("<!--")),
        ("one line", fill("a")),
        ("one line of html", format!("<div {}", fill("a"))),
        ("quotes", fill("> ")),
        ("deep", deep),
        (
            "columns",
            format!(
                "{}|\n{}|\n{}",
                "|a".repeat(5000),
                "|-".repeat(5000),
                fill("|\n")
            ),
        ),
        ("rows", format!("|a|\n|-|\n{}", fill("|b|\n"))),
        ("footnotes", fill("[^a]: ")),
        ("references", long_target),
        ("tasks", fill("- [ ] a\n")),
    ];
    for (name, input) in inputs {
        let started = Instant::now();
        let found = document(&input);
        let took = started.elapsed();
        assert!(found.blocks.len() <= MAX_BLOCKS + 1, "{name}");
        assert!(took < Duration::from_secs(60), "{name}: {took:?}");
        println!("{name}: {took:?}, {} blocks", found.blocks.len());
    }
}

/// Pieces of Markdown in any order.
fn markdownish() -> impl Strategy<Value = String> {
    let part = prop_oneof![
        Just("\n".to_owned()),
        Just("\n\n".to_owned()),
        Just(" ".to_owned()),
        Just("# ".to_owned()),
        Just("> ".to_owned()),
        Just("- ".to_owned()),
        Just("1. ".to_owned()),
        Just("[ ] ".to_owned()),
        Just("```".to_owned()),
        Just("rust".to_owned()),
        Just("*".to_owned()),
        Just("**".to_owned()),
        Just("~~".to_owned()),
        Just("`".to_owned()),
        Just("[".to_owned()),
        Just("](".to_owned()),
        Just(")".to_owned()),
        Just("![".to_owned()),
        Just("|".to_owned()),
        Just("-|-".to_owned()),
        Just("[^a]".to_owned()),
        Just("[^a]: ".to_owned()),
        Just("<!--".to_owned()),
        Just("-->".to_owned()),
        Just("<a>".to_owned()),
        Just("---".to_owned()),
        "[a-zż\u{202e}\0]{1,6}",
        "\\PC{1,4}",
    ];
    proptest::collection::vec(part, 0..200).prop_map(|parts| parts.concat())
}

proptest! {
    #[test]
    fn any_text_gives_a_bounded_document(source in markdownish()) {
        let found = document(&source);
        prop_assert!(found.blocks.len() <= MAX_BLOCKS);
        for &block in found.anchors.values() {
            prop_assert!(block <= found.blocks.len());
        }
        let lines = u32::try_from(source.split('\n').count()).unwrap();
        for block in &found.blocks {
            prop_assert!(block.line <= lines);
            match &block.kind {
                BlockKind::Code { text, spans, .. } => {
                    for span in spans {
                        prop_assert!(text.get(span.start as usize..span.end as usize).is_some());
                    }
                }
                BlockKind::Row { cells, columns, .. } => {
                    prop_assert_eq!(cells.len(), columns.widths.len());
                }
                _ => {}
            }
        }
    }

    #[test]
    fn any_bytes_do_not_panic(source in "\\PC{0,300}") {
        let _ = document(&source);
    }
}

/// The link targets of all runs of a document.
fn linked(source: &str) -> Vec<(String, String)> {
    let document = parse(source, false, &CancelToken::default()).unwrap();
    let mut found = Vec::new();
    for block in &document.blocks {
        let texts: Vec<&Inline> = match &block.kind {
            BlockKind::Paragraph(text) | BlockKind::Heading { text, .. } => vec![text],
            BlockKind::Row { cells, .. } => cells.iter().collect(),
            _ => Vec::new(),
        };
        for run in texts.into_iter().flatten() {
            if let Some(target) = &run.link {
                found.push((run.text.clone(), target.to_string()));
            }
        }
    }
    found
}

fn addresses(source: &str) -> Vec<String> {
    linked(source).into_iter().map(|(text, _)| text).collect()
}

#[test]
fn bare_addresses_are_links() {
    assert_eq!(
        linked("see www.example.org/a_b?x=1&amp;y=2, and HTTPS://example.org."),
        [
            (
                "www.example.org/a_b?x=1&y=2".to_owned(),
                "http://www.example.org/a_b?x=1&y=2".to_owned()
            ),
            (
                "HTTPS://example.org".to_owned(),
                "HTTPS://example.org".to_owned()
            ),
        ]
    );
    for (source, address) in [
        ("(http://a.org/x_(y))", "http://a.org/x_(y)"),
        ("http://a.org/))).", "http://a.org/"),
        ("http://a.org/x; and", "http://a.org/x"),
        ("**http://a.org**", "http://a.org"),
        ("_www.a.org_", "www.a.org"),
        ("~~http://a.org~~", "http://a.org"),
        ("http://a.org<br>", "http://a.org"),
        ("# at http://localhost:8080/", "http://localhost:8080/"),
        ("| a |\n|---|\n| http://a.org |", "http://a.org"),
    ] {
        assert_eq!(addresses(source), [address], "{source}");
    }
    for source in [
        "xhttp://a.org",
        "[http://a.org]",
        "`http://a.org`",
        "```\nhttp://a.org\n```",
        "http://",
        "www.",
        "www.a_b.org",
        "see http://.",
        "ftp://a.org",
    ] {
        assert_eq!(addresses(source), [""; 0], "{source}");
    }
    // Inside a link nothing is linked again.
    assert_eq!(
        linked("[at http://b.org](http://a.org)"),
        [("at http://b.org".to_owned(), "http://a.org".to_owned())]
    );
}

#[test]
fn hostile_addresses_stay_bounded() {
    // Hidden and direction-changing characters are written out in the target.
    assert_eq!(
        linked("http://a.org/\u{202e}txt")[0].1,
        "http://a.org/%E2%80%AEtxt"
    );
    for source in [
        "http://".repeat(600_000),
        format!("http://a.org/{}", "(".repeat(1_000_000)),
        format!("{}http://a.org", "(".repeat(1_000_000)),
        format!("http://a.org{}", ")".repeat(1_000_000)),
        "www.a.org ".repeat(400_000),
        "(http://".repeat(500_000),
    ] {
        let started = std::time::Instant::now();
        let document = parse(&source, false, &CancelToken::default()).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        for (text, target) in linked(&source) {
            assert!(text.len() <= MAX_TARGET && target.len() <= MAX_TARGET + 16);
        }
        assert!(document.blocks.len() <= MAX_BLOCKS);
    }
}

#[test]
fn a_long_code_block_keeps_its_whole_source() {
    let code = (0..100).fold(String::new(), |mut code, n| {
        let _ = write!(code, "line {n}\r\n");
        code
    });
    let source = format!("```\n{code}```\n\n```\nshort\n```\n");
    let document = parse(&source, false, &CancelToken::default()).unwrap();
    let wholes: Vec<_> = document
        .blocks
        .iter()
        .filter_map(|block| match &block.kind {
            BlockKind::Code { whole, .. } => Some(whole.as_deref()),
            _ => None,
        })
        .collect();
    let expected = code.replace('\r', "");
    assert_eq!(wholes, [Some(expected.trim_end()), None, None, None]);
}

#[test]
fn a_long_cell_asks_for_its_whole_width() {
    let text = format!("|a|b|\n|-|-|\n|{}|{}|\n", "x".repeat(66), "y".repeat(5000));
    let found = document(&text);
    let BlockKind::Row { columns, .. } = &found.blocks[0].kind else {
        panic!("row");
    };
    assert_eq!(columns.widths, [66, 200]);
}
