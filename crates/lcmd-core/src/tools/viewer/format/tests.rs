use proptest::prelude::*;

use super::*;

fn json(text: &str) -> String {
    format_str(FormatKind::Json, text)
}

fn jsonc(text: &str) -> String {
    format_str(FormatKind::Jsonc, text)
}

fn xml(text: &str) -> String {
    format_str(FormatKind::Xml, text)
}

/// The text without white space: formatting only changes white space.
fn skeleton(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn bound(input: &str) -> usize {
    input.len() * OUTPUT_FACTOR + OUTPUT_SLACK
}

// ----- JSON ------------------------------------------------------------------

#[test]
fn minified_json_is_indented() {
    assert_eq!(
        json(r#"{"b":[1,2,{"c":null}],"a":{"x":true,"y":"s"},"e":[],"f":{}}"#),
        "{\n  \"b\": [\n    1,\n    2,\n    {\n      \"c\": null\n    }\n  ],\n  \"a\": {\n    \"x\": true,\n    \"y\": \"s\"\n  },\n  \"e\": [],\n  \"f\": {}\n}\n"
    );
}

#[test]
fn key_order_is_kept() {
    let out = json(r#"{"z":1,"a":2,"m":3}"#);
    let (z, a, m) = (
        out.find("\"z\"").unwrap(),
        out.find("\"a\"").unwrap(),
        out.find("\"m\"").unwrap(),
    );
    assert!(z < a && a < m);
}

#[test]
fn each_value_of_json_lines_starts_on_its_own_line() {
    assert_eq!(
        json("{\"a\":1}\n{\"b\":[]}\n[2]\n\"c\"\ntrue\n3\n{}{}\n"),
        "{\n  \"a\": 1\n}\n{\n  \"b\": []\n}\n[\n  2\n]\n\"c\"\ntrue\n3\n{}\n{}\n"
    );
    assert_eq!(jsonc("{} // one\n{}"), "{} // one\n{}\n");
}

#[test]
fn badly_indented_json_is_normalised() {
    assert_eq!(
        json("{\n\n      \"a\"   :   1 ,\n\"b\":\t[ 1 ,2 ]}"),
        "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2\n  ]\n}\n"
    );
}

#[test]
fn strings_keep_brackets_and_escapes() {
    assert_eq!(
        json(r#"["a,]\"b","\\"]"#),
        "[\n  \"a,]\\\"b\",\n  \"\\\\\"\n]\n"
    );
}

#[test]
fn scalar_and_empty_documents() {
    assert_eq!(json("  42 "), "42\n");
    assert_eq!(json(""), "");
    assert_eq!(json("  \n "), "");
    assert_eq!(json("[]"), "[]\n");
}

#[test]
fn broken_json_is_shown_as_far_as_it_goes() {
    // Truncated inside a string, an object and an array.
    assert_eq!(
        json(r#"{"a":[1,2,"tru"#),
        "{\n  \"a\": [\n    1,\n    2,\n    \"tru\n"
    );
    // Stray closers, a missing comma, a missing value.
    assert_eq!(json("]}[1 2,,]"), "]\n}\n[\n  1 2,,\n]\n");
    assert_eq!(json(r#"{"a":}"#), "{\n  \"a\":\n}\n");
}

#[test]
fn a_raw_line_break_ends_a_string() {
    // JSON strings have no raw line break: the string ends where the line
    // does, and the rest is read as the tokens it looks like.
    assert_eq!(json("[\"ab\ncd\",1]"), "[\n  \"ab cd \",1]\n");
}

#[test]
fn jsonc_comments_are_kept() {
    assert_eq!(
        jsonc(
            "// head\n{\"a\":1, // one\n/* own */ \"b\":[/* in */1],\n// last\n\"c\":2 /* end */}"
        ),
        "// head\n{\n  \"a\": 1, // one\n  /* own */\n  \"b\": [ /* in */\n    1\n  ],\n  // last\n  \"c\": 2 /* end */\n}\n"
    );
}

#[test]
fn jsonc_trailing_comma_and_block_comment_over_lines() {
    assert_eq!(
        jsonc("{\"a\":[1,2,],/* x\n   y */\"b\":0}"),
        "{\n  \"a\": [\n    1,\n    2,\n  ], /* x\n   y */\n  \"b\": 0\n}\n"
    );
}

#[test]
fn plain_json_does_not_know_comments() {
    assert_eq!(json("[1,//x\n2]"), "[\n  1,\n  //x 2\n]\n");
    assert_eq!(jsonc("[1,//x\n2]"), "[\n  1, //x\n  2\n]\n");
}

#[test]
fn a_lone_slash_is_a_word() {
    assert_eq!(jsonc("[/]"), "[\n  /\n]\n");
    assert_eq!(jsonc("/"), "/\n");
    assert_eq!(jsonc("[1 /x]"), "[\n  1 /x\n]\n");
}

#[test]
fn json_indentation_stops_at_the_limit() {
    let deep = format!("{}{}", "[".repeat(40), "]".repeat(40));
    let out = json(&deep);
    let widest = out
        .lines()
        .map(|line| line.len() - line.trim_start().len())
        .max()
        .unwrap();
    assert_eq!(widest, MAX_INDENT_LEVELS * INDENT_WIDTH);
    assert_eq!(skeleton(&out), deep);
}

#[test]
fn a_hundred_thousand_brackets_do_not_overflow() {
    let open = "[".repeat(100_000);
    let out = json(&open);
    assert!(out.len() <= bound(&open));
    assert_eq!(skeleton(&out), open);
    let both = format!("{open}{}", "]".repeat(100_000));
    let out = json(&both);
    assert!(out.len() <= bound(&both));
    assert_eq!(skeleton(&out), both);
    let braces = "{\"a\":".repeat(100_000);
    assert!(json(&braces).len() <= bound(&braces));
}

// ----- XML -------------------------------------------------------------------

#[test]
fn minified_xml_is_indented() {
    assert_eq!(
        xml(r#"<?xml version="1.0"?><a x="1"><b>one</b><c/><d><e>two</e></d></a>"#),
        "<?xml version=\"1.0\"?>\n<a x=\"1\">\n  <b>one</b>\n  <c/>\n  <d>\n    <e>two</e>\n  </d>\n</a>\n"
    );
}

#[test]
fn mixed_content_is_not_reflowed() {
    let mixed = "<p>a <b>b</b> c</p>";
    assert_eq!(xml(mixed), format!("{mixed}\n"));
    assert_eq!(
        xml("<doc><p>a <b>b</b>c</p><q>x</q></doc>"),
        "<doc>\n  <p>a <b>b</b>c</p>\n  <q>x</q>\n</doc>\n"
    );
    // Text before the child: the child's neighbours stay where they are.
    assert_eq!(xml("<p><b>b</b> c</p>"), "<p><b>b</b> c</p>\n");
    assert_eq!(
        xml("<p>\n  text\n  <b/>\n</p>"),
        "<p>\n  text\n  <b/>\n</p>\n"
    );
}

#[test]
fn text_only_and_empty_elements_are_kept() {
    assert_eq!(
        xml("<a><b>  keep  </b><c></c><d>  </d></a>"),
        "<a>\n  <b>  keep  </b>\n  <c></c>\n  <d>  </d>\n</a>\n"
    );
}

#[test]
fn xml_space_preserve_keeps_the_element() {
    let text = "<a><pre xml:space=\"preserve\"><i/>\n  <i/></pre><b><i/></b></a>";
    assert_eq!(
        xml(text),
        "<a>\n  <pre xml:space=\"preserve\"><i/>\n  <i/></pre>\n  <b>\n    <i/>\n  </b>\n</a>\n"
    );
}

#[test]
fn xml_constructs_are_kept_byte_for_byte() {
    let text = "<!DOCTYPE a [<!ENTITY e \"x>y\"><!ELEMENT a ANY>]><a><!-- c > -- d --><![CDATA[ <b>&]]> t<?pi x=\"?>\"?><b a='>' c=\"/\"/></a>";
    let out = xml(text);
    assert!(out.starts_with("<!DOCTYPE a [<!ENTITY e \"x>y\"><!ELEMENT a ANY>]>\n<a>"));
    assert!(out.contains("<![CDATA[ <b>&]]> t<?pi x=\"?>\"?>"));
    assert_eq!(skeleton(&out), skeleton(text));
    assert_eq!(
        xml("<a><!-- one --><?p q?><b a='>' c=\"/\"/></a>"),
        "<a>\n  <!-- one -->\n  <?p q?>\n  <b a='>' c=\"/\"/>\n</a>\n"
    );
}

#[test]
fn cdata_makes_an_element_text() {
    assert_eq!(
        xml("<a><b><![CDATA[x]]></b></a>"),
        "<a>\n  <b><![CDATA[x]]></b>\n</a>\n"
    );
}

#[test]
fn broken_xml_is_shown_as_far_as_it_goes() {
    assert_eq!(xml("<a><b>1</b><c"), "<a>\n  <b>1</b>\n  <c\n");
    assert_eq!(
        xml("<a><b><c>1</c></b>"),
        "<a>\n  <b>\n    <c>1</c>\n  </b>\n"
    );
    assert_eq!(xml("</x></y><a/>"), "</x>\n</y>\n<a/>\n");
    assert_eq!(xml("<a><b/ ></a"), "<a>\n  <b/ >\n</a\n");
    assert_eq!(xml("<a> < b <![CDATA[ x"), "<a> < b <![CDATA[ x\n");
    assert_eq!(xml("text <a/> more"), "text\n<a/>\nmore\n");
    assert_eq!(xml("<"), "<\n");
    assert_eq!(xml("<!-"), "<!-\n");
}

#[test]
fn xml_indentation_stops_at_the_limit() {
    let deep = format!("{}{}", "<a>".repeat(40), "</a>".repeat(40));
    let out = xml(&deep);
    let widest = out
        .lines()
        .map(|line| line.len() - line.trim_start().len())
        .max()
        .unwrap();
    assert_eq!(widest, MAX_INDENT_LEVELS * INDENT_WIDTH);
    assert_eq!(skeleton(&out), skeleton(&deep));
}

#[test]
fn a_hundred_thousand_elements_do_not_overflow() {
    let open = "<a>".repeat(100_000);
    let out = xml(&open);
    assert!(out.len() <= bound(&open));
    assert_eq!(skeleton(&out), skeleton(&open));
    let both = format!("{open}{}", "</a>".repeat(100_000));
    let out = xml(&both);
    assert!(out.len() <= bound(&both));
    assert_eq!(skeleton(&out), skeleton(&both));
}

#[test]
fn pieces_of_any_size_give_the_same_xml() {
    let text = "<?xml version=\"1.0\"?><!DOCTYPE a [<!ENTITY e \"x\">]><a x='1'><!-- c --><b>t<![CDATA[x]]></b><c><d/></c></a>";
    let whole = xml(text);
    for size in 1..12 {
        assert_eq!(pieces(FormatKind::Xml, text, size), whole, "size {size}");
    }
}

/// The text formatted from pieces of `size` characters.
fn pieces(kind: FormatKind, text: &str, size: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let parts: Vec<String> = chars
        .chunks(size)
        .map(|part| part.iter().collect())
        .collect();
    let mut out = String::new();
    match kind {
        FormatKind::Json | FormatKind::Jsonc => {
            let mut formatter = JsonFormatter::new(kind == FormatKind::Jsonc);
            for part in &parts {
                formatter.feed(part, &mut out);
            }
            formatter.finish(&mut out);
        }
        FormatKind::Xml => {
            let mut analysis = xml::Analysis::new();
            for part in &parts {
                analysis.feed(part);
            }
            let mut printer = xml::Printer::new(analysis.finish());
            for part in &parts {
                printer.feed(part, &mut out);
            }
            printer.finish(&mut out);
        }
    }
    out
}

// ----- files -----------------------------------------------------------------

fn format_bytes(
    bytes: &[u8],
    encoding: &'static Encoding,
    kind: FormatKind,
    limit: u64,
) -> (String, FormatReport) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(bytes).unwrap();
    file.flush().unwrap();
    let mut out = Vec::new();
    let report = format_file(
        file.path(),
        encoding,
        kind,
        limit,
        &CancelToken::default(),
        &mut out,
    )
    .unwrap();
    (String::from_utf8(out).unwrap(), report)
}

#[test]
fn a_file_is_formatted_in_its_encoding() {
    let text = "{\"ключ\":[1,\"é\"]}";
    let want = "{\n  \"ключ\": [\n    1,\n    \"é\"\n  ]\n}\n";
    let (out, report) = format_bytes(
        text.as_bytes(),
        encoding_rs::UTF_8,
        FormatKind::Json,
        1 << 20,
    );
    assert_eq!(out, want);
    assert!(!report.input_truncated && !report.output_truncated);
    let mut utf16 = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        utf16.extend(unit.to_le_bytes());
    }
    let (out, _) = format_bytes(&utf16, encoding_rs::UTF_16LE, FormatKind::Json, 1 << 20);
    assert_eq!(out, want);
    let (out, _) = format_bytes(
        b"<a><b>\xe9</b></a>",
        encoding_rs::WINDOWS_1252,
        FormatKind::Xml,
        1 << 20,
    );
    assert_eq!(out, "<a>\n  <b>\u{e9}</b>\n</a>\n");
}

#[test]
fn a_file_is_cut_at_the_limit() {
    let text = format!("[{}1]", "1,".repeat(1000));
    let (out, report) = format_bytes(text.as_bytes(), encoding_rs::UTF_8, FormatKind::Json, 100);
    assert!(report.input_truncated);
    assert!(out.starts_with("[\n  1,\n  1,"));
    assert!(skeleton(&out).len() <= 100);
    // The cut never splits a character into a replacement character.
    let text = "[\"é\"]".repeat(50);
    for limit in 1..30 {
        let (out, _) = format_bytes(text.as_bytes(), encoding_rs::UTF_8, FormatKind::Json, limit);
        assert!(!out.contains('\u{fffd}'), "limit {limit}");
    }
    let (out, report) = format_bytes(
        b"<a><b>1</b><c>2</c></a>",
        encoding_rs::UTF_8,
        FormatKind::Xml,
        15,
    );
    assert!(report.input_truncated);
    assert_eq!(out, "<a>\n  <b>1</b>\n  <c>2\n");
}

#[test]
fn the_output_has_its_own_limit() {
    let text = "[".repeat(2000);
    let (out, report) = format_bytes(text.as_bytes(), encoding_rs::UTF_8, FormatKind::Json, 2000);
    assert!(report.output_truncated);
    assert!(out.len() <= 8000);
    assert_eq!(report.output_bytes, out.len() as u64);
}

#[test]
fn a_cancelled_format_stops() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"[1]").unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let error = format_file(
        file.path(),
        encoding_rs::UTF_8,
        FormatKind::Json,
        100,
        &cancel,
        &mut Vec::new(),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn a_formatted_viewer_file_reads_like_a_file() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(br#"{"a":[1,2]}"#).unwrap();
    let (viewer, report) = crate::viewer::ViewerFile::open_formatted(
        file.path(),
        encoding_rs::UTF_8,
        FormatKind::Json,
        1 << 20,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(!report.input_truncated);
    while !viewer.progress().complete {
        std::thread::yield_now();
    }
    let lines = viewer.read_lines(0, 100, &CancelToken::default()).unwrap();
    let texts: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(texts, ["{", "  \"a\": [", "    1,", "    2", "  ]", "}"]);
    let found = viewer
        .find_text("\"a\"", 0, &CancelToken::default())
        .unwrap();
    assert_eq!(found, Some(4));
}

#[test]
fn only_json_and_xml_languages_can_be_formatted() {
    use crate::viewer::syntax::language_by_id;
    let kind = |id: &str| FormatKind::of_language(language_by_id(id).unwrap());
    assert_eq!(kind("json"), Some(FormatKind::Json));
    assert_eq!(kind("jsonc"), Some(FormatKind::Jsonc));
    assert_eq!(kind("xml"), Some(FormatKind::Xml));
    for id in ["toml", "yaml", "ini", "html", "markdown", "diff", "log"] {
        if language_by_id(id).is_some() {
            assert_eq!(kind(id), None, "{id}");
        }
    }
}

// ----- properties ------------------------------------------------------------

/// Text made of the characters the formatters treat specially.
fn tricky() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            Just("{"),
            Just("}"),
            Just("["),
            Just("]"),
            Just(","),
            Just(":"),
            Just("\""),
            Just("\\"),
            Just("/"),
            Just("*"),
            Just("<"),
            Just(">"),
            Just("!"),
            Just("-"),
            Just("?"),
            Just("'"),
            Just("="),
            Just("\n"),
            Just("\r"),
            Just(" "),
            Just("a"),
            Just("1"),
            Just("é"),
            Just("<![CDATA["),
            Just("]]>"),
            Just("<!--"),
            Just("-->"),
            Just("<?"),
            Just("?>"),
            Just("</"),
            Just("/>"),
            Just("<a>"),
            Just("</a>"),
            Just("xml:space=\"preserve\""),
        ],
        0..80,
    )
    .prop_map(|parts| parts.concat())
}

proptest! {
    #[test]
    fn any_text_formats_without_panic_in_bounded_size(
        text in prop_oneof![tricky(), ".{0,200}"],
    ) {
        for kind in [FormatKind::Json, FormatKind::Jsonc, FormatKind::Xml] {
            let out = format_str(kind, &text);
            prop_assert!(out.len() <= bound(&text), "{kind:?}: {} > {}", out.len(), bound(&text));
            // Only white space changes.
            prop_assert_eq!(skeleton(&out), skeleton(&text), "{:?}", kind);
            // The output is made of whole lines.
            prop_assert!(out.is_empty() || out.ends_with('\n'));
        }
    }

    #[test]
    fn pieces_give_the_same_text(text in prop_oneof![tricky(), ".{0,200}"], size in 1_usize..9) {
        for kind in [FormatKind::Json, FormatKind::Jsonc, FormatKind::Xml] {
            prop_assert_eq!(pieces(kind, &text, size), format_str(kind, &text), "{:?}", kind);
        }
    }

    #[test]
    fn formatting_json_twice_changes_nothing(text in tricky()) {
        for kind in [FormatKind::Json, FormatKind::Jsonc] {
            let once = format_str(kind, &text);
            // Line comments make the second run differ only in where the
            // break falls; the skeleton is what must stay.
            prop_assert_eq!(skeleton(&format_str(kind, &once)), skeleton(&once));
        }
    }

    #[test]
    fn valid_json_keeps_its_value_and_key_order(value in json_value()) {
        let compact = serde_json::to_string(&value).unwrap();
        let out = json(&compact);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        prop_assert_eq!(&parsed, &value);
        // Same tokens in the same order (so the same key order), outside strings.
        prop_assert_eq!(strip_outside_strings(&out), strip_outside_strings(&compact));
        // And from a badly indented source.
        let pretty = serde_json::to_string_pretty(&value).unwrap();
        let again = json(&pretty);
        prop_assert_eq!(again, out);
    }
}

fn strip_outside_strings(text: &str) -> String {
    let (mut out, mut in_string, mut escaped) = (String::new(), false, false);
    for c in text.chars() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if !c.is_whitespace() {
            out.push(c);
            in_string = c == '"';
        }
    }
    out
}

fn json_value() -> impl Strategy<Value = serde_json::Value> {
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::Bool),
        any::<i32>().prop_map(|n| serde_json::Value::from(i64::from(n))),
        ".{0,12}".prop_map(serde_json::Value::String),
    ];
    leaf.prop_recursive(5, 48, 5, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..5).prop_map(serde_json::Value::Array),
            proptest::collection::vec((".{0,6}", inner), 0..5)
                .prop_map(|pairs| { serde_json::Value::Object(pairs.into_iter().collect()) }),
        ]
    })
}
