use std::fmt::Write as _;

use proptest::prelude::*;

use super::language::interpreter;
use super::*;

/// Lexes `text` line by line and writes every span as `«kind:text»`.
fn render(language: &'static Language, text: &str) -> String {
    let highlighter = language.highlighter();
    let mut state = Highlighter::initial_state();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut spans = Vec::new();
        state = highlighter.lex_line(line, state, &mut spans);
        let mut shown = String::new();
        let mut at = 0;
        for span in &spans {
            shown.push_str(&line[at..span.range().start]);
            let _ = write!(shown, "«{}:{}»", span.kind.name(), &line[span.range()]);
            at = span.range().end;
        }
        shown.push_str(&line[at..]);
        out.push(shown);
    }
    out.join("\n")
}

fn lang(id: &str) -> &'static Language {
    language_by_id(id).unwrap_or_else(|| panic!("no language {id}"))
}

/// One line of `text` (a whole sample is fine) rendered, for short checks.
fn one(id: &str, text: &str) -> String {
    render(lang(id), text)
}

// ----- samples ---------------------------------------------------------------

macro_rules! sample {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("samples/", $name, ".sample")),
            include_str!(concat!("samples/", $name, ".expected")),
        )
    };
}

const SAMPLES: &[(&str, &str, &str)] = &[
    sample!("ini"),
    sample!("properties"),
    sample!("env"),
    sample!("gitconfig"),
    sample!("editorconfig"),
    sample!("service"),
    sample!("desktop"),
    sample!("registry"),
    sample!("toml"),
    sample!("json"),
    sample!("jsonc"),
    sample!("yaml"),
    sample!("diff"),
    sample!("jsonl"),
    sample!("log"),
    sample!("log_apps"),
    sample!("log_json"),
    sample!("log_system"),
    sample!("log_traces"),
    sample!("log_web"),
    sample!("log_windows"),
    sample!("shell"),
    sample!("python"),
    sample!("ruby"),
    sample!("perl"),
    sample!("powershell"),
    sample!("makefile"),
    sample!("dockerfile"),
    sample!("nix"),
    sample!("hcl"),
    sample!("r"),
    sample!("xml"),
    sample!("html"),
    sample!("markdown"),
    sample!("csv"),
    sample!("csv_semicolon"),
    sample!("tsv"),
    sample!("fstab"),
    sample!("crontab"),
    sample!("hosts"),
    sample!("passwd"),
    sample!("group"),
    sample!("po"),
    sample!("cue"),
    sample!("srt"),
    sample!("vtt"),
    sample!("bat"),
    sample!("c"),
    sample!("cpp"),
    sample!("rust"),
    sample!("go"),
    sample!("java"),
    sample!("csharp"),
    sample!("javascript"),
    sample!("typescript"),
    sample!("kotlin"),
    sample!("swift"),
    sample!("dart"),
    sample!("php"),
    sample!("css"),
    sample!("scss"),
    sample!("sql"),
    sample!("lua"),
    sample!("sieve"),
    sample!("email"),
];

/// The language of each sample (the sample's name is not always its id).
fn sample_language(name: &str) -> &'static Language {
    match name {
        "service" => lang("systemd"),
        name if name.starts_with("log_") => lang("log"),
        "csv_semicolon" => lang("csv"),
        other => lang(other),
    }
}

#[test]
fn samples_give_the_expected_spans() {
    let mut failures = Vec::new();
    for (name, source, expected) in SAMPLES {
        let got = render(sample_language(name), source);
        if got.trim_end() != expected.trim_end() {
            failures.push(format!("=== {name}\n{got}\n"));
        }
    }
    assert!(
        failures.is_empty(),
        "samples differ from their .expected files:\n{}",
        failures.join("\n")
    );
}

#[test]
fn every_language_has_a_sample() {
    for language in languages() {
        let id = if language.id == "systemd" {
            "service"
        } else {
            language.id
        };
        assert!(
            SAMPLES.iter().any(|(name, ..)| *name == id),
            "no sample for {}",
            language.id
        );
    }
}

// ----- detail checks of constructs -------------------------------------------

#[test]
fn key_value_details() {
    assert_eq!(
        one("ini", "key = 5 ; note"),
        "«key:key» «punctuation:=» «number:5» «comment:; note»"
    );
    assert_eq!(
        one("ini", "[a]\nx = \"q\""),
        "«punctuation:[»«tag:a»«punctuation:]»\n«key:x» «punctuation:=» «string:\"q\"»"
    );
    // A property without a separator is a key with a value after white space.
    assert_eq!(one("properties", "name Jane"), "«key:name» Jane");
    // A trailing backslash continues the value, the next line is not a key.
    assert_eq!(
        one("properties", "a=1 \\\nb=2"),
        "«key:a»«punctuation:=»«number:1» \\\nb=2"
    );
    // A double-quoted value goes over lines in `.env` files.
    assert_eq!(
        one("env", "A=\"x\ny\" # c\nB=1"),
        "«key:A»«punctuation:=»«string:\"x»\n«string:y\"» «comment:# c»\n«key:B»«punctuation:=»«number:1»"
    );
    assert_eq!(
        one("registry", "\"v\"=dword:00000001"),
        "«key:\"v\"»«punctuation:=»«keyword:dword:»«number:00000001»"
    );
}

#[test]
fn json_details() {
    assert_eq!(
        one("json", "{\"a\":[1,\"b\",null]}"),
        "«punctuation:{»«key:\"a\"»«punctuation::[»«number:1»«punctuation:,»«string:\"b\"»«punctuation:,»«keyword:null»«punctuation:]}»"
    );
    // A block comment of JSONC spans lines; plain JSON has no comments.
    assert_eq!(
        one("jsonc", "/* a\nb */ 1"),
        "«comment:/* a»\n«comment:b */» «number:1»"
    );
    assert_eq!(one("json", "// x"), "// x");
    // An unterminated string stops at the end of the line.
    assert_eq!(one("json", "\"abc\n1"), "«string:\"abc»\n«number:1»");
}

#[test]
fn toml_details() {
    assert_eq!(
        one("toml", "a.b = \"x\""),
        "«key:a»«punctuation:.»«key:b» «punctuation:=» «string:\"x\"»"
    );
    assert_eq!(
        one("toml", "[[a.\"b c\"]]"),
        "«punctuation:[[»«tag:a.\"b c\"»«punctuation:]]»"
    );
    // A multi-line string carries over; text in it is no key.
    assert_eq!(
        one("toml", "x = '''\na = 1\n'''"),
        "«key:x» «punctuation:=» «string:'''»\n«string:a = 1»\n«string:'''»"
    );
    // Inside an inline table keys are keys again after a comma.
    assert_eq!(
        one("toml", "p = {x = 1, y = 2}"),
        "«key:p» «punctuation:=» «punctuation:{»«key:x» «punctuation:=» «number:1»«punctuation:,» «key:y» «punctuation:=» «number:2»«punctuation:}»"
    );
}

#[test]
fn yaml_details() {
    assert_eq!(
        one("yaml", "a: |\n  x: y\nb: 1"),
        "«key:a»«punctuation::» «punctuation:|»\n  «string:x: y»\n«key:b»«punctuation::» «number:1»"
    );
    // A block scalar under a list entry ends when the indent returns.
    assert_eq!(
        one("yaml", "- |\n  text\n- next"),
        "«punctuation:-» «punctuation:|»\n  «string:text»\n«punctuation:-» next"
    );
    assert_eq!(
        one("yaml", "k: [a, 1]"),
        "«key:k»«punctuation::» «punctuation:[»a«punctuation:,» «number:1»«punctuation:]»"
    );
    assert_eq!(
        one("yaml", "url: http://a:1 # c"),
        "«key:url»«punctuation::» http://a:1 «comment:# c»"
    );
}

#[test]
fn diff_details() {
    // Counts keep a removed `--` line from being a file header.
    let text = "@@ -1,2 +1,1 @@\n--x\n y\n--- a/next\n+++ b/next";
    assert_eq!(
        one("diff", text),
        "«changed:@@ -1,2 +1,1 @@»\n«removed:--x»\n y\n«tag:--- a/next»\n«tag:+++ b/next»"
    );
    assert_eq!(one("diff", "3,4c5"), "«changed:3,4c5»");
}

#[test]
fn log_details() {
    assert_eq!(
        one("log", "2024-01-02 03:04:05 ERROR boom"),
        "«comment:2024-01-02 03:04:05» «removed:ERROR» boom"
    );
    assert_eq!(
        one("log", "see 10.1.2.3:80 and 999.1.1.1"),
        "see «number:10.1.2.3:80» and 999.1.1.1"
    );
    // A level written in lower case in the middle of a sentence is text.
    assert_eq!(one("log", "an error occurred"), "an error occurred");
    assert_eq!(one("log", "error: boom"), "«removed:error»: boom");
}

#[test]
fn log_false_alarms() {
    for text in [
        "the last error: none was found",
        "see /var/log/error/x and http://example.com/error: page",
        "0 errors, 0 warnings, Permission denied",
        "version 6.1.0.4 of x",
        "released 1.2.3",
    ] {
        let shown = one("log", text);
        assert!(!shown.contains("removed"), "{shown}");
        assert!(!shown.contains("changed"), "{shown}");
        assert!(!shown.contains("«number"), "{shown}");
        assert!(!shown.contains("«comment"), "{shown}");
    }
    // Cut off trace lines.
    for text in [
        "  at ",
        "\tat ",
        "  File \"",
        "At line:",
        "panicked at ",
        "PS ",
    ] {
        lex_text("log", text);
    }
    // A number is a status only after the request of an access log line.
    let shown = one("log", "2024-01-02 03:04:05 took 404 ms, 500 items");
    assert!(
        !shown.contains("changed") && !shown.contains("removed"),
        "{shown}"
    );
}

#[test]
fn log_w3c_columns_follow_the_fields_line() {
    let text = "#Fields: date sc-status\n2024-01-02 404\n#Fields: date time x\n2024-01-02 404 1";
    let shown = one("log", text);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines[1], "«comment:2024-01-02» «changed:404»");
    // Another list of fields: no status column any more.
    assert_eq!(lines[3], "«comment:2024-01-02» 404 1");
    assert_resumable("log", text);
}

/// Lexes `text` line by line; the spans of every line and the state before it.
fn lex_text(id: &str, text: &str) -> (Vec<Vec<Span>>, Vec<LexState>) {
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    lex_all(lang(id).highlighter(), &lines)
}

/// Lexing from the state saved before any line gives the spans of lexing from
/// the start.
fn assert_resumable(id: &str, text: &str) {
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let highlighter = lang(id).highlighter();
    let (all, states) = lex_all(highlighter, &lines);
    for split in 0..lines.len() {
        let mut state = states[split];
        for (offset, line) in lines[split..].iter().enumerate() {
            let mut spans = Vec::new();
            state = highlighter.lex_line(line, state, &mut spans);
            assert_eq!(spans, all[split + offset], "{id}: line {}", split + offset);
        }
    }
}

/// The carry at the start of line `line` of `text`.
fn carry_before(id: &str, text: &str, line: usize) -> Carry {
    lex_text(id, text).1[line].carry
}

// ----- scripts, markup, columns ---------------------------------------------------

#[test]
fn shell_details() {
    // A here document: the body is a string with variables, the end line a tag.
    assert_eq!(
        one("shell", "cat <<EOF\nhi $USER\nEOF\nls"),
        "cat «punctuation:<<»«tag:EOF»\n«string:hi »«tag:$USER»\n«tag:EOF»\nls"
    );
    // A quoted word makes the body raw; `<<-` lets the end line be indented.
    assert_eq!(
        one("shell", "cat <<-'X'\n$a\n\tX\n$b"),
        "cat «punctuation:<<-'»«tag:X»«punctuation:'»\n«string:$a»\n\t«tag:X»\n«tag:$b»"
    );
    // Without `-` the end word must start the line; `<<<` is no here document.
    assert_eq!(carry_before("shell", "cat <<X\n  X\nX", 2), Carry::Heredoc);
    assert_eq!(carry_before("shell", "cat <<<word\nx", 1), Carry::None);
    // A shift in arithmetic is no here document.
    assert_eq!(carry_before("shell", "echo $((1<<n))\nx", 1), Carry::None);
    // An end word longer than the state can hold is not tracked.
    let long = "A".repeat(Word::CAPACITY + 1);
    assert_eq!(
        carry_before("shell", &format!("cat <<{long}\nx"), 1),
        Carry::None
    );
    let fits = "A".repeat(Word::CAPACITY);
    assert_eq!(
        carry_before("shell", &format!("cat <<{fits}\nx"), 1),
        Carry::Heredoc
    );
    // `$#` and `a#b` are no comments.
    assert_eq!(
        one("shell", "echo $# a#b # c"),
        "«keyword:echo» «tag:$#» a#b «comment:# c»"
    );
    // An escaped quote does not open a string.
    assert_eq!(one("shell", "echo \\\" x"), "«keyword:echo» \\\" x");
    // Assignments, also several before a command.
    assert_eq!(
        one("shell", "A=1 B=\"x\" cmd"),
        "«key:A»«punctuation:=»«number:1» «key:B»«punctuation:=»«string:\"x\"» cmd"
    );
}

#[test]
fn python_details() {
    assert_eq!(
        one("python", "x = \"\"\"a\nb\"\"\" + 1"),
        "x «punctuation:=» «string:\"\"\"a»\n«string:b\"\"\"» + «number:1»"
    );
    // Prefixes belong to the string; a raw string keeps its backslash.
    assert_eq!(
        one("python", "r'\\' + b\"x\""),
        "«string:r'\\'» + «string:b\"x\"»"
    );
    // An escaped quote stays inside; a plain string ends at the line's end.
    assert_eq!(
        one("python", "'a\\'b' c\n'open\nx"),
        "«string:'a\\'b'» c\n«string:'open»\nx"
    );
    assert_eq!(
        one("python", "def f(): pass"),
        "«keyword:def» «tag:f»«punctuation:():» «keyword:pass»"
    );
}

#[test]
fn other_script_details() {
    // PowerShell: here-string, doubled quote, scope in a variable.
    assert_eq!(
        one("powershell", "$a = @\"\nx $b\n\"@ + 1"),
        "«tag:$a» «punctuation:=» «punctuation:@\"»\n«string:x »«tag:$b»\n«tag:\"@» + «number:1»"
    );
    assert_eq!(
        one("powershell", "'it''s' $env:PATH"),
        "«string:'it''s'» «tag:$env:PATH»"
    );
    // Perl POD and Ruby `=begin` blocks are comments to their end line.
    assert_eq!(
        one("perl", "=pod\ntext\n=cut\nmy $x;"),
        "«comment:=pod»\n«comment:text»\n«comment:=cut»\n«keyword:my» «tag:$x»«punctuation:;»"
    );
    assert_eq!(
        one("ruby", "=begin\nx\n=end\n:sym"),
        "«comment:=begin»\n«comment:x»\n«comment:=end»\n«tag::sym»"
    );
    // Makefile: targets, variables and assignments.
    assert_eq!(
        one("makefile", "a b: c\nX := $(Y)\n\t$(CC) $@"),
        "«tag:a b»«punctuation::» c\n«key:X» «punctuation::=» «tag:$(Y)»\n\t«tag:$(CC)» «tag:$@»"
    );
    // Dockerfile instructions only start a line.
    assert_eq!(
        one("dockerfile", "RUN echo run\nFROM x AS y"),
        "«keyword:RUN» echo run\n«keyword:FROM» x «keyword:AS» y"
    );
    // Nix: `''` strings go over lines; `//` is the update operator.
    assert_eq!(
        one("nix", "a = ''x\n${y}'';\nb // c"),
        "«key:a» «punctuation:=» «string:''x»\n«tag:${y}»«string:''»«punctuation:;»\nb // c"
    );
    // HCL: interpolation and all three comment forms.
    assert_eq!(
        one("hcl", "a = \"x-${v}\" // c\n/* d */ # e"),
        "«key:a» «punctuation:=» «string:\"x-»«tag:${v}»«string:\"» «comment:// c»\n«comment:/* d */» «comment:# e»"
    );
    // R: an assignment arrow and a named argument.
    assert_eq!(
        one("r", "x <- f(y = 1)"),
        "«key:x» «punctuation:<-» f«punctuation:(»«key:y» «punctuation:=» «number:1»«punctuation:)»"
    );
}

#[test]
fn sieve_details() {
    assert_eq!(
        one("sieve", "IF Size :Over 100k { DISCARD; }"),
        "«keyword:IF» «keyword:Size» «key::Over» «number:100k» «punctuation:{» «keyword:DISCARD»«punctuation:;» «punctuation:}»"
    );
    // Words in strings and comments are not coloured; escapes do not close.
    assert_eq!(
        one("sieve", "\"if \\\" \\\\\" # stop\n/* keep */x 2Kb 3T"),
        "«string:\"if \\\" \\\\\"» «comment:# stop»\n«comment:/* keep */»x 2Kb 3T"
    );
    // Block comments do not nest.
    assert_eq!(
        one("sieve", "/* a /* b\n*/ keep */"),
        "«comment:/* a /* b»\n«comment:*/» «keyword:keep» */"
    );
    assert_eq!(
        one("sieve", "\"a ${x.y} ${1} ${no ${} b\""),
        "«string:\"a »«tag:${x.y}»«string: »«tag:${1}»«string: ${no ${} b\"»"
    );
    assert_eq!(
        one("sieve", "Text:\t# c\nif\n..\n. \n.x\n.\nif"),
        "«keyword:Text:»\t«comment:# c»\n«string:if»\n«string:..»\n«string:. »\n«string:.x»\n«string:.»\n«keyword:if»"
    );
    // `text:` with something after it, a tag and a longer word open nothing.
    for line in [
        "body :text",
        "body :text:",
        "text: x",
        "context:",
        "\"text:\"",
    ] {
        let state = lang("sieve").highlighter().lex_line(
            line,
            Highlighter::initial_state(),
            &mut Vec::new(),
        );
        assert_eq!(state, Highlighter::initial_state(), "{line}");
    }
    assert_eq!(carry_before("sieve", "/*\nx", 1), Carry::Block);
    assert_eq!(carry_before("sieve", "\"\nx", 1), Carry::String);
    assert_eq!(carry_before("sieve", "text:\nx", 1), Carry::Heredoc);
}

#[test]
fn email_details() {
    // Names end at a colon without space; other lines of the headers are plain.
    assert_eq!(
        one("email", "not a header\nX-Empty:\n"),
        "not a header\n«key:X-Empty»«punctuation::»"
    );
    // Borders are those of the headers seen: folded, quoted, any case, also
    // one that itself ends in `--`.
    let text =
        "Content-Type: multipart/mixed;\n boundary = \"=_a--\"\n\n--=_a--\n\n--=_a----\n--=_a--";
    assert_eq!(
        one("email", text).lines().skip(3).collect::<Vec<_>>(),
        ["«changed:--=_a--»", "", "«changed:--=_a----»", "--=_a--"]
    );
    // Only a `Content-Type` names a boundary.
    assert_eq!(
        one("email", "Subject: boundary=x\n\n--x").lines().last(),
        Some("--x")
    );
    // A part without headers or an empty line before the next border.
    let text = "Content-Type: multipart/mixed; boundary=b\n\n--b\n--b\nSubject: s";
    assert!(one("email", text).ends_with("«key:Subject»«punctuation::» «string:s»"));
    // The state is bounded: the deepest of too many boundaries are not kept,
    // the outer ones stay.
    let mut text = String::new();
    for depth in 0..mail::MAX_BOUNDARIES + 2 {
        let _ = write!(
            text,
            "Content-Type: multipart/mixed; boundary=b{depth}\n\n--b{depth}\n"
        );
    }
    let last = mail::MAX_BOUNDARIES + 1;
    let kept = mail::MAX_BOUNDARIES - 1;
    let _ = write!(text, "\n--b{last}\n--b{kept}\n\n--b0--");
    let shown = one("email", &text);
    let tail: Vec<&str> = shown.lines().rev().take(4).collect();
    assert_eq!(tail[3], format!("--b{last}"));
    assert_eq!(tail[2], format!("«changed:--b{kept}»"));
    assert_eq!(tail[0], "«changed:--b0--»");
    // Base64 is left alone, whatever it holds, and so is the header that says so
    // for the part after it.
    let text = "Content-Type: multipart/mixed; boundary=b\n\n--b\n\
                Content-Transfer-Encoding: BASE64\n\n> QUJD\n--b\n\n> quote";
    let shown = one("email", text);
    assert!(shown.contains("\n> QUJD\n"), "{shown}");
    assert!(shown.ends_with("«keyword:> quote»"), "{shown}");
    assert_resumable("email", include_str!("samples/email.sample"));
}

#[test]
fn messages_are_told_by_their_name_not_their_content_type() {
    assert_eq!(detected("a.EML", "", None), Some("email"));
    assert_eq!(detected("a.eml.bak", "", None), Some("email"));
    assert_eq!(
        detected("notes", "Subject: x", Some("message/rfc822")),
        None
    );
}

#[test]
fn markup_details() {
    assert_eq!(
        one("xml", "<a b=\"c\">t &amp; u</a>"),
        "«punctuation:<»«tag:a» «key:b»«punctuation:=»«string:\"c\"»«punctuation:>»t «keyword:&amp;» u«punctuation:</»«tag:a»«punctuation:>»"
    );
    // A tag, a quoted value and a comment can each go over lines.
    assert_eq!(carry_before("xml", "<a b=\"x\ny\">", 1), Carry::Tag);
    assert_eq!(carry_before("xml", "<a\nb=\"1\">", 1), Carry::Tag);
    assert_eq!(carry_before("xml", "<!-- x\ny -->", 1), Carry::Block);
    assert_eq!(carry_before("xml", "<![CDATA[x\ny]]>", 1), Carry::Block);
    assert_eq!(carry_before("xml", "<!-- x --> <a>\ny", 1), Carry::None);
    // An unfinished tag is given up where a new one starts.
    assert_eq!(carry_before("xml", "<a b=\n<c>\nz", 2), Carry::None);
    // HTML script text goes on up to its end tag, whatever its case.
    let script = "<script>\nif (a<b) {}\n</SCRIPT>x";
    assert_eq!(carry_before("html", script, 1), Carry::Raw);
    assert_eq!(carry_before("html", script, 2), Carry::Raw);
    assert_eq!(carry_before("xml", "<script>\nx", 1), Carry::None);
}

const OPEN_SCRIPT: &str = "«punctuation:<»«tag:script»«punctuation:>»";
const CLOSE_SCRIPT: &str = "«punctuation:</»«tag:script»«punctuation:>»";

#[test]
fn html_scripts_and_styles_are_lexed() {
    assert_eq!(
        one("html", "<script>var a = 1 // c</script><p>x"),
        "«punctuation:<»«tag:script»«punctuation:>»«keyword:var» a «punctuation:=» «number:1» «comment:// c»«punctuation:</»«tag:script»«punctuation:><»«tag:p»«punctuation:>»x"
    );
    assert_eq!(
        one("html", "<style>p { margin: 0 }</style>"),
        "«punctuation:<»«tag:style»«punctuation:>»p «punctuation:{» «key:margin»«punctuation::» «number:0» «punctuation:}</»«tag:style»«punctuation:>»"
    );
    // Block comments, template strings and CSS blocks go over lines.
    assert_eq!(
        one("html", "<script>\n/* a\nb */ `c ${\nd}`\n</script>"),
        format!(
            "{OPEN_SCRIPT}\n«comment:/* a»\n«comment:b */» «string:`c »«punctuation:${{»\nd«punctuation:}}»«string:`»\n{CLOSE_SCRIPT}"
        )
    );
    assert_eq!(
        one("html", "<style>a {\ncolor: red }\n</style>")
            .lines()
            .nth(1),
        Some("«key:color»«punctuation::» red «punctuation:}»")
    );
    // Several blocks on one line, and code between them stays HTML.
    let two = one(
        "html",
        "<script>if</script> if <style>a{}</style> <script>for</script>",
    );
    assert!(two.contains("«keyword:if»"), "{two}");
    assert!(two.contains("«keyword:for»"), "{two}");
    assert!(two.contains("» if «"), "{two}");
}

#[test]
fn html_end_tags_end_the_text_as_in_browsers() {
    // Inside a string or a comment as well.
    assert_eq!(
        one("html", "<script>a = \"</script>\" if"),
        "«punctuation:<»«tag:script»«punctuation:>»a «punctuation:=» «string:\"»«punctuation:</»«tag:script»«punctuation:>»\" if"
    );
    let comment = "<script>\n/* a\n</ScRiPt >\nif";
    assert_eq!(carry_before("html", comment, 2), Carry::Raw);
    assert_eq!(carry_before("html", comment, 3), Carry::None);
    assert!(!one("html", comment).contains("keyword"));
    // Only a whole name: white space, `/`, `>` or the end of the line follow.
    assert_eq!(
        carry_before("html", "<script>\n</scripts>\nx", 2),
        Carry::Raw
    );
    assert_eq!(carry_before("html", "<style>\n</script>\nx", 2), Carry::Raw);
    assert_eq!(carry_before("html", "<script>\n</script\n>", 2), Carry::Tag);
    assert_eq!(
        carry_before("html", "<script>\n</script/>\nx", 2),
        Carry::None
    );
}

#[test]
fn html_script_and_style_types() {
    // What the second line of the element `start` with the text `body` shows.
    let second = |start: &str, body: &str| {
        let text = format!("{start}\n{body}");
        one("html", &text).lines().last().unwrap_or("").to_owned()
    };
    let js = "«keyword:if» «punctuation:(»a«punctuation:)»";
    for start in [
        "<script>",
        "<script type=module>",
        "<script type=\"\">",
        "<SCRIPT TYPE='Text/JavaScript; charset=utf-8'>",
        "<script defer type = \" module \">",
        "<script\n type\n=\n\"module\"\n>",
        "<script data-type=\"x/y\">",
    ] {
        assert_eq!(second(start, "if (a)"), js, "{start}");
    }
    let json = "«punctuation:{»«key:\"a\"»«punctuation::» «keyword:true»«punctuation:}»";
    for start in [
        "<script type=\"application/json\">",
        "<script type=application/ld+json>",
        "<script type=\"importmap\">",
        "<script\ntype=\n'importmap'>",
        "<script type=\"importmap\" type=\"module\">",
    ] {
        assert_eq!(second(start, "{\"a\": true}"), json, "{start}");
    }
    for start in [
        "<script type=\"text/template\">",
        "<script type=text/x-unknown>",
        "<script type=\"te\nxt\">",
        "<style type=\"text/less\">",
    ] {
        assert_eq!(
            second(start, "if (a) { b: 1 }"),
            "if (a) { b: 1 }",
            "{start}"
        );
    }
    // Plain text still ends at its own end tag.
    let plain = "<script type=x>\n</style>\n</script>\ny";
    assert_eq!(carry_before("html", plain, 2), Carry::Raw);
    assert_eq!(carry_before("html", plain, 3), Carry::None);
    assert_eq!(second("<style type=text/css>", "a{}"), "a«punctuation:{}»");
    // A self-closing tag has no text.
    assert_eq!(carry_before("html", "<script src=x />\nif", 1), Carry::None);
}

#[test]
fn html_inside_a_markdown_fence_keeps_the_script_state() {
    let text = "```html\n<script type=\"module\">\n/* a\nif */ if\n</script>\n```\nif";
    assert_eq!(carry_before("markdown", text, 3), Carry::Fence);
    let shown = one("markdown", text);
    assert!(shown.contains("«comment:if */» «keyword:if»"), "{shown}");
    assert!(shown.ends_with("\nif"), "{shown}");
    assert_resumable("markdown", text);
}

#[test]
fn markdown_details() {
    // A fence names its language: the lines are lexed by it, with its state.
    let text = "```python\nx = \"\"\"a\nb\"\"\"\n```\ny";
    assert_eq!(
        one("markdown", text),
        "«punctuation:```»«tag:python»\nx «punctuation:=» «string:\"\"\"a»\n«string:b\"\"\"»\n«punctuation:```»\ny"
    );
    // A longer fence is not closed by a shorter one; tildes are fences too.
    assert_eq!(carry_before("markdown", "````\n```\nx", 2), Carry::Fence);
    assert_eq!(carry_before("markdown", "~~~\nx", 1), Carry::Fence);
    assert_eq!(carry_before("markdown", "```\nx\n```\ny", 3), Carry::None);
    // An unknown language shows the lines as strings.
    assert_eq!(
        one("markdown", "```nolang\ncode\n```"),
        "«punctuation:```»«tag:nolang»\n«string:code»\n«punctuation:```»"
    );
    // Markdown inside a fence is no nested lexer.
    assert_eq!(
        one("markdown", "```markdown\n# not a heading\n```"),
        "«punctuation:```»«tag:markdown»\n«string:# not a heading»\n«punctuation:```»"
    );
    assert_eq!(
        one("markdown", "## H\n- *a* **b** `c`"),
        "«punctuation:##» «tag:H»\n«punctuation:-» «punctuation:*»«number:a»«punctuation:*» «punctuation:**»«keyword:b»«punctuation:**» «string:`c`»"
    );
    assert_eq!(
        one("markdown", "[t](u) snake_case_name 2 * 3 * 4"),
        "«punctuation:[»«key:t»«punctuation:](»«string:u»«punctuation:)» snake_case_name 2 * 3 * 4"
    );
    assert_eq!(carry_before("markdown", "<!-- a\nb", 1), Carry::Block);
}

#[test]
fn columns_details() {
    // Each column has its colour; quoted fields hold commas and doubled quotes.
    assert_eq!(
        one("csv", "a,\"b,\"\"c\"\"\",3"),
        "«key:a»«punctuation:,»«string:\"b,\"\"c\"\"\"»«punctuation:,»«number:3»"
    );
    // A quoted field over lines keeps its column for the lines after it.
    assert_eq!(
        one("csv", "a,\"b\nc\",d,e"),
        "«key:a»«punctuation:,»«string:\"b»\n«string:c\"»«punctuation:,»«number:d»«punctuation:,»«tag:e»"
    );
    assert_eq!(carry_before("csv", "a,\"b\nc\",d", 1), Carry::String);
    // The first line decides the separator: here a semicolon, so commas are
    // text; ties go to the comma; quoted separators do not count.
    assert_eq!(
        one("csv", "a;b,c;d\n1,2;3"),
        "«key:a»«punctuation:;»«string:b,c»«punctuation:;»«number:d»\n«key:1,2»«punctuation:;»«string:3»"
    );
    assert_eq!(
        one("csv", "a,b;c\nx;y,z"),
        "«key:a»«punctuation:,»«string:b;c»\n«key:x;y»«punctuation:,»«string:z»"
    );
    assert_eq!(
        one("csv", "\"a;b;c\",d\ne;f,g"),
        "«key:\"a;b;c\"»«punctuation:,»«string:d»\n«key:e;f»«punctuation:,»«string:g»"
    );
    assert_eq!(
        one("csv", "a|b|c"),
        "«key:a»«punctuation:|»«string:b»«punctuation:|»«number:c»"
    );
    // Later lines never change it.
    assert_eq!(lex_text("csv", "a;b\n1,2,3,4\n5").1[2].sep, b';');
    assert_eq!(one("tsv", "a\tb"), "«key:a»«punctuation:\t»«string:b»");
    assert_eq!(
        one("crontab", "*/5 * * * * run it\n@reboot go\nA=b c"),
        "«number:*/5» «number:*» «number:*» «number:*» «number:*» «string:run it»\n«keyword:@reboot» «string:go»\n«key:A»«punctuation:=»«string:b c»"
    );
    assert_eq!(
        one("hosts", "1.2.3.4 a b # c"),
        "«number:1.2.3.4» «key:a» «tag:b» «comment:# c»"
    );
}

#[test]
fn prefix_details() {
    assert_eq!(
        one("po", "#, fuzzy\nmsgstr[1] \"x\\n\"\n\"more\""),
        "«punctuation:#,» «keyword:fuzzy»\n«keyword:msgstr»«punctuation:[»«number:1»«punctuation:]» «string:\"x\\n\"»\n«string:\"more\"»"
    );
    assert_eq!(
        one(
            "srt",
            "12\n00:00:01,000 --> 00:00:02,000\nIt <b>costs</b> 5"
        ),
        "«number:12»\n«number:00:00:01,000» «punctuation:-->» «number:00:00:02,000»\nIt «tag:<b>»costs«tag:</b>» 5"
    );
    assert_eq!(
        one("cue", "  track 02 audio\nREM x y"),
        "  «keyword:track» «number:02» audio\n«keyword:REM» «comment:x y»"
    );
}

#[test]
fn bat_details() {
    assert_eq!(
        one("bat", "@echo off\nrem hi\n:: no\n:top\nset X=%Y% \"a %Z%\""),
        "«punctuation:@»«keyword:echo» off\n«keyword:rem» «comment:hi»\n«comment::: no»\n«tag::top»\n«keyword:set» «key:X»«punctuation:=»«tag:%Y%» «string:\"a »«tag:%Z%»«string:\"»"
    );
}

// ----- the C-like family ---------------------------------------------------------

#[test]
fn clike_comments_and_strings() {
    // Nested block comments (Rust), also over lines.
    assert_eq!(
        one("rust", "/* a /* b */ c\nd */ e"),
        "«comment:/* a /* b */ c»\n«comment:d */» e"
    );
    assert_eq!(
        carry_before("rust", "/* a /* b */ c\nd */ e", 1),
        Carry::Block
    );
    // A C comment does not nest.
    assert_eq!(
        one("c", "/* a /* b */ c */"),
        "«comment:/* a /* b */» c «punctuation:*/»"
    );
    // The nesting depth is bounded.
    let deep = format!("{}\nx", "/*".repeat(100));
    let (_, states) = lex_text("rust", &deep);
    assert_eq!(states[1].depth, super::clike::MAX_NESTING);
    // Raw strings of Rust: the hashes decide where it closes.
    assert_eq!(
        one("rust", "let s = r##\"a \"# b\"##;"),
        "«keyword:let» s «punctuation:=» «string:r##\"a \"# b\"##»«punctuation:;»"
    );
    assert_eq!(carry_before("rust", "r#\"x\ny\"# z", 1), Carry::String);
    assert_eq!(
        one("rust", "r#\"x\ny\"# z"),
        "«string:r#\"x»\n«string:y\"#» z"
    );
    // Lifetimes, labels and chars.
    assert_eq!(
        one("rust", "&'a str 'x' '\\n' 'b: loop"),
        "«punctuation:&»«tag:'a» «keyword:str» «string:'x'» «string:'\\n'» «tag:'b»«punctuation::» «keyword:loop»"
    );
    // A C++ raw string with a delimiter.
    assert_eq!(
        one("cpp", "auto s = R\"xy(a)\" z)xy\"; int t"),
        "«keyword:auto» s «punctuation:=» «string:R\"xy(a)\" z)xy\"»«punctuation:;» «keyword:int» t"
    );
    // A delimiter longer than 16 characters is not one.
    let long = format!("R\"{}(x)\"", "d".repeat(17));
    assert!(!one("cpp", &long).contains("«string:R"));
    // Go raw strings go over lines.
    assert_eq!(carry_before("go", "x := `a\nb`", 1), Carry::String);
    // SQL: a doubled quote stays in the string; strings and block comments
    // go over lines; dollar-quoted strings close with their own tag.
    assert_eq!(one("sql", "'it''s'"), "«string:'it''s'»");
    assert_eq!(carry_before("sql", "'a\nb'", 1), Carry::String);
    assert_eq!(carry_before("sql", "/* a\nb */ c", 1), Carry::Block);
    assert_eq!(
        one("sql", "select $q$ a $$ b $q$ from"),
        "«keyword:select» «string:$q$ a $$ b $q$» «keyword:from»"
    );
    assert_eq!(
        one("sql", "SeLeCt 1 -- x"),
        "«keyword:SeLeCt» «number:1» «comment:-- x»"
    );
    // Lua long brackets of every level.
    assert_eq!(
        one("lua", "--[==[ a ]] b\nc ]==] d"),
        "«comment:--[==[ a ]] b»\n«comment:c ]==]» d"
    );
    assert_eq!(
        one("lua", "x = [=[a]]b]=] y"),
        "x «punctuation:=» «string:[=[a]]b]=]» y"
    );
    assert_eq!(
        one("lua", "a[b[1]]"),
        "a«punctuation:[»b«punctuation:[»«number:1»«punctuation:]]»"
    );
    assert_eq!(one("lua", "-- [[ not long"), "«comment:-- [[ not long»");
    // A trailing backslash goes on; an unclosed string does not.
    assert_eq!(carry_before("c", "\"a\\\nb\"", 1), Carry::String);
    assert_eq!(carry_before("c", "\"a\nb", 1), Carry::None);
    assert_eq!(carry_before("javascript", "'a\nb", 1), Carry::None);
    // PHP here documents.
    assert_eq!(
        one("php", "$x = <<<EOT\n  a $b\n  EOT;\n$y"),
        "«tag:$x» «punctuation:=» «punctuation:<<<»«tag:EOT»\n«string:  a $b»\n  «tag:EOT»«punctuation:;»\n«tag:$y»"
    );
    // Preprocessor lines and attributes.
    assert_eq!(
        one("c", "#include <stdio.h>\n  # define X 1"),
        "«tag:#include» «string:<stdio.h>»\n  «tag:# define» X «number:1»"
    );
    assert_eq!(
        one("rust", "#[derive(Debug)]\nfoo!(1)"),
        "«tag:#[derive(Debug)]»\n«tag:foo!»«punctuation:(»«number:1»«punctuation:)»"
    );
}

#[test]
fn clike_regular_expression_or_division() {
    for (text, expected) in [
        ("a / b / c", "a «punctuation:/» b «punctuation:/» c"),
        ("x = /re/g", "x «punctuation:=» «string:/re/g»"),
        ("return /re/", "«keyword:return» «string:/re/»"),
        (
            "(a+b)/2",
            "«punctuation:(»a«punctuation:+»b«punctuation:)/»«number:2»",
        ),
        (
            "a[0] / 2 / 3",
            "a«punctuation:[»«number:0»«punctuation:]» «punctuation:/» «number:2» «punctuation:/» «number:3»",
        ),
        (
            "this / 2 / 3",
            "«keyword:this» «punctuation:/» «number:2» «punctuation:/» «number:3»",
        ),
        ("x = /[/]\\//i", "x «punctuation:=» «string:/[/]\\//i»"),
        (
            "f(/a/, /b/)",
            "f«punctuation:(»«string:/a/»«punctuation:,» «string:/b/»«punctuation:)»",
        ),
        ("typeof /x/", "«keyword:typeof» «string:/x/»"),
        (
            "x = 1 / 2 // c",
            "x «punctuation:=» «number:1» «punctuation:/» «number:2» «comment:// c»",
        ),
        ("</div>", "«punctuation:</»div«punctuation:>»"),
        // No closing slash on the line: an operator.
        ("x = /open", "x «punctuation:=» «punctuation:/»open"),
    ] {
        assert_eq!(one("javascript", text), expected, "{text}");
        assert_eq!(one("typescript", text), expected, "{text}");
    }
    // The token before decides across lines.
    assert_eq!(
        one("javascript", "x = a +\n/re/.test(y)"),
        "x «punctuation:=» a «punctuation:+»\n«string:/re/».test«punctuation:(»y«punctuation:)»"
    );
    assert_eq!(
        one("javascript", "x = a\n/b/c"),
        "x «punctuation:=» a\n«punctuation:/»b«punctuation:/»c"
    );
    // Other languages never see a regular expression.
    assert_eq!(
        one("go", "x = /re/g"),
        "x «punctuation:=» «punctuation:/»re«punctuation:/»g"
    );
}

#[test]
fn clike_template_strings() {
    assert_eq!(
        one("javascript", "`a ${b + `c ${d}`} e` + f"),
        "«string:`a »«punctuation:${»b «punctuation:+» «string:`c »«punctuation:${»d«punctuation:}»«string:`»«punctuation:}»«string: e`» «punctuation:+» f"
    );
    // Over lines, with braces inside the interpolation.
    let text = "x = `a ${ {k: 1}.k +\n  2 } b\nc`;\ny";
    let (_, states) = lex_text("javascript", text);
    assert_eq!(states[1].carry, Carry::None);
    assert_ne!(states[1].braces, 0);
    assert_eq!(states[2].carry, Carry::String);
    assert_eq!(states[3].carry, Carry::None);
    assert_eq!(states[3].braces, 0);
    // Too deep an interpolation stays plain text, and the state stays valid.
    let deep = "`${".repeat(40);
    let (_, states) = lex_text("javascript", &format!("{deep}\nx"));
    assert!(state_is_valid(&states[1]));
    // A brace without an interpolation is plain.
    assert_eq!(one("javascript", "a } b"), "a «punctuation:}» b");
}

#[test]
fn clike_css_details() {
    assert_eq!(
        one("css", "a:hover { color: red; margin: -1px; }"),
        "a«tag::hover» «punctuation:{» «key:color»«punctuation::» red«punctuation:;» «key:margin»«punctuation::» «number:-1px»«punctuation:;» «punctuation:}»"
    );
    assert_eq!(
        one("css", ".a #b { background: #fff url(x.png) !important }"),
        "«tag:.a» «tag:#b» «punctuation:{» «key:background»«punctuation::» «number:#fff» url«punctuation:(»«string:x.png»«punctuation:)» «keyword:!important» «punctuation:}»"
    );
    assert_eq!(
        one("css", "@media (min-width: 10px) {"),
        "«keyword:@media» «punctuation:(»«key:min-width»«punctuation::» «number:10px»«punctuation:)» «punctuation:{»"
    );
    assert_eq!(
        one("scss", "$a: 1; // c\n.b { &:hover { x: $a; } }"),
        "«key:$a»«punctuation::» «number:1»«punctuation:;» «comment:// c»\n«tag:.b» «punctuation:{» «punctuation:&»«tag::hover» «punctuation:{» «key:x»«punctuation::» «tag:$a»«punctuation:;» «punctuation:}» «punctuation:}»"
    );
    assert_eq!(carry_before("css", "/* a\nb */", 1), Carry::Block);
    // `//` is not a comment in plain CSS.
    assert!(!one("css", "a { b: url(//x) }").contains("comment"));
}

#[test]
fn multi_line_constructs_resume_from_a_saved_state() {
    for (id, text) in [
        ("shell", "a=1\ncat <<EOF\nx $y\nEOF\nb \"m\nn\" c\nd"),
        ("shell", "cat <<-'A' | wc\n\tbody\n\tA\nok"),
        ("python", "s = \"\"\"a\nb\n\"\"\"\nr = r'''\n\\n'''\nz"),
        ("ruby", "=begin\nx\n=end\nputs <<~T\n  a\n  T\nb"),
        ("perl", "=pod\nx\n=cut\nprint <<\"E\";\nv $a\nE\nz"),
        ("powershell", "<# a\nb #>\n$x = @'\nraw\n'@\n\"m\nn\""),
        ("nix", "a = ''\n x ${y}\n'';\n/* c\nd */ e"),
        ("hcl", "/* c\nd */\nx = <<EOT\n${a}\nEOT\ny = 1"),
        ("dockerfile", "RUN <<EOF\nset -e\nEOF\nCMD x"),
        (
            "xml",
            "<a\n b=\"x\ny\"\n c='1'>t</a>\n<!--\nc\n-->\n<![CDATA[\nd\n]]>\n<?pi\nx?>",
        ),
        (
            "html",
            "<script>\nx<y\n</script>\n<style\n>\na\n</style>\n<p>",
        ),
        (
            "html",
            "<script\ntype=\n\"module\">/* a\nb */ `c ${\n{d: 1}} e` / 2\n'f\\\ng'</script><style>/* h\ni */ a {\nj: \"k\\\nl\" }</style>x\n<script type=importmap>\n{\n</script>",
        ),
        (
            "markdown",
            "```sh\ncat <<EOF\nx\nEOF\n```\n<!-- c\nd -->\n~~~xml\n<a\nb='1'>\n~~~\nt",
        ),
        (
            "rust",
            "a /* b /* c\n*/ d\n*/ e\nr##\"x\n\"# y\n\"## z\n\"s\\\nt\" u",
        ),
        ("cpp", "R\"d(a\nb)\" c\n)d\" e\n/* x\ny */ z"),
        ("c", "/* a\nb */ c\n#define X \\\n1\n\"a\\\nb\" d"),
        ("go", "x := `a\nb` // c\ny"),
        (
            "javascript",
            "`a ${b +\n c} d\ne ${`f\ng ${h}`} i`\n/* c\nd */ x",
        ),
        ("typescript", "x = `${a\n}\nb`\ny / z"),
        ("kotlin", "\"\"\"a\nb\"\"\" c\n/* x /* y\n*/ z\n*/ w"),
        ("swift", "#\"a\nb\"# c\n\"\"\"\nx\n\"\"\" d"),
        ("java", "\"\"\"\nx \"y\"\n\"\"\" z"),
        ("csharp", "@\"a\nb\"\"c\" d\n\"\"\"\nx\n\"\"\" e"),
        ("dart", "\'\'\'a\nb\'\'\' c\nr\'x\\\' d"),
        ("php", "$a = <<<EOT\nx\nEOT;\n$b = 'a\nb';\n/* c\nd */"),
        ("css", "a { b: \"x\\\ny\"; }\n/* c\nd */ e { f: g }"),
        ("scss", "a {\n  // c\n  b: 1;\n}"),
        (
            "sql",
            "select 'a\nb', 'c''\nd' /* e\nf */ -- g\n$$ x\ny $$ z",
        ),
        ("lua", "x = [==[a\n]]b\n]==] y\n--[[ c\nd ]] e\n--[=[\nf]=]"),
        (
            "sieve",
            "/* a\nb */ set \"a\nb ${c}\" text: # d\n..\n.x\n.\nstop;",
        ),
        (
            "markdown",
            "```sieve\nvacation text:\nAway\n.\n/* c\nd */\n```\nt",
        ),
        (
            "log",
            "#Fields: date sc-status\n2024-01-02 404\ntext\n2024-01-03 200",
        ),
        (
            "markdown",
            "```log\n#Fields: date sc-status\n2024-01-02 404\n```\nt",
        ),
        ("csv", "a,\"b\nc\"\"\nd\",e\nf,g"),
        ("csv", "a;\"b,\nc;\"\";d\n\",e;f\ng,h;i"),
    ] {
        assert_resumable(id, text);
    }
}

// ----- detection ---------------------------------------------------------------

fn detected(name: &str, first: &str, content_type: Option<&str>) -> Option<&'static str> {
    detect(name, first, content_type).map(|language| language.id)
}

#[test]
fn detects_by_name_and_extension() {
    for (name, id) in [
        ("Cargo.lock", "toml"),
        ("cargo.lock", "toml"),
        ("pyproject.toml", "toml"),
        ("data.JSON", "json"),
        ("settings.json", "jsonc"),
        ("/home/me/.config/Code/User/settings.json", "jsonc"),
        ("a.yml", "yaml"),
        ("fix.patch", "diff"),
        ("x.log", "log"),
        ("x.log.1", "log"),
        ("Xorg.0.log.old", "log"),
        ("syslog", "log"),
        (".env", "env"),
        (".env.local", "env"),
        (".gitconfig", "gitconfig"),
        (".editorconfig", "editorconfig"),
        ("foo.service", "systemd"),
        ("app.desktop", "desktop"),
        ("tweak.reg", "registry"),
        ("my.ini", "ini"),
        ("config.toml.example", "toml"),
        ("a.b.properties", "properties"),
        ("run.sh", "shell"),
        (".bashrc", "shell"),
        ("PKGBUILD", "shell"),
        ("a.fish", "shell"),
        ("a.py", "python"),
        ("Gemfile", "ruby"),
        ("a.rb", "ruby"),
        ("a.pl", "perl"),
        ("a.ps1", "powershell"),
        ("Makefile", "makefile"),
        ("Makefile.am", "makefile"),
        ("rules.mk", "makefile"),
        ("Dockerfile", "dockerfile"),
        ("Dockerfile.dev", "dockerfile"),
        ("Containerfile", "dockerfile"),
        ("main.tf", "hcl"),
        ("a.nix", "nix"),
        ("a.R", "r"),
        ("pom.xml", "xml"),
        ("icon.svg", "xml"),
        ("window.ui", "xml"),
        ("index.html", "html"),
        ("README.md", "markdown"),
        ("data.csv", "csv"),
        ("data.tsv", "tsv"),
        ("fstab", "fstab"),
        ("crontab", "crontab"),
        ("hosts", "hosts"),
        ("passwd", "passwd"),
        ("group", "group"),
        ("lcmd.pot", "po"),
        ("pl.po", "po"),
        ("a.cue", "cue"),
        ("a.srt", "srt"),
        ("a.vtt", "vtt"),
        ("go.bat", "bat"),
        ("RUN.CMD", "bat"),
        ("a.c", "c"),
        ("a.h", "c"),
        ("a.hpp", "cpp"),
        ("a.cc", "cpp"),
        ("a.CPP", "cpp"),
        ("a.cxx", "cpp"),
        ("lib.rs", "rust"),
        ("main.go", "go"),
        ("A.java", "java"),
        ("a.cs", "csharp"),
        ("a.js", "javascript"),
        ("a.mjs", "javascript"),
        ("a.cjs", "javascript"),
        ("a.jsx", "javascript"),
        ("a.ts", "typescript"),
        ("a.tsx", "typescript"),
        ("a.mts", "typescript"),
        ("a.kt", "kotlin"),
        ("build.gradle.kts", "kotlin"),
        ("a.swift", "swift"),
        ("a.dart", "dart"),
        ("index.php", "php"),
        ("a.phtml", "php"),
        ("a.css", "css"),
        ("a.scss", "scss"),
        ("schema.sql", "sql"),
        ("a.lua", "lua"),
        ("app.js.bak", "javascript"),
        ("filter.sieve", "sieve"),
        ("filter.SIV", "sieve"),
        (".dovecot.sieve", "sieve"),
        (".dovecot.sieve.bak", "sieve"),
    ] {
        assert_eq!(detected(name, "", None), Some(id), "{name}");
    }
    assert_eq!(detected("notes.txt", "", None), None);
    assert_eq!(detected("noextension", "", None), None);
    assert_eq!(detected(".hidden", "", None), None);
    // Compiled scripts are binary.
    assert_eq!(detected(".dovecot.svbin", "", None), None);
}

#[test]
fn detects_logs_by_name_and_rotation() {
    for name in [
        "access.log",
        "access_log",
        "ssl_access_log",
        "example.com-access_log",
        "error_log",
        "error_log.1",
        "access_log-20240305",
        "app.log.1",
        "app.log.2024-03-05",
        "app.log-20240305",
        "app.log.20240305",
        "app-2024-03-05.log",
        "catalina.out",
        "catalina.out.1",
        "nohup.out",
        "syslog",
        "syslog.1",
        "messages",
        "messages-20240305",
        "maillog",
        "mail.log",
        "mail.err",
        "boot.log",
        "core.log",
        "server.err",
        "CBS.log",
        "setuperr.log",
        "/var/log/secure",
        "/var/log/cron",
        "/var/log/secure-20240305",
    ] {
        assert_eq!(detected(name, "", None), Some("log"), "{name}");
    }
    for name in ["a.jsonl", "events.NDJSON"] {
        assert_eq!(detected(name, "", None), Some("jsonl"), "{name}");
    }
}

#[test]
fn names_that_are_no_logs() {
    for name in [
        "login",
        "catalog",
        "change_log",
        "secure",
        "cron",
        "lastlog",
        "wtmp",
        "/var/log/wtmp.db",
        "/etc/cron.d/logrotate",
        "xorg.conf",
        "syslog.conf",
        "messages-en.json.orig.txt",
        "backup-2024-03-05",
        "app.log.gz",
    ] {
        assert_eq!(detected(name, "", None), None, "{name}");
    }
    for (name, id) in [
        ("blog.md", "markdown"),
        ("dialog.xml", "xml"),
        ("messages.c", "c"),
        ("messages-en.properties", "properties"),
        ("syslog.py", "python"),
    ] {
        assert_eq!(detected(name, "", None), Some(id), "{name}");
    }
}

#[test]
fn detects_logs_by_the_first_line_of_files_without_an_extension() {
    let lines = [
        "192.0.2.7 - - [05/Mar/2024:10:15:30 +0000] \"GET / HTTP/1.1\" 200 12",
        "example.com:80 192.0.2.7 - - [05/Mar/2024:10:15:30 +0000] \"GET / HTTP/1.1\" 200 12",
        "Mar  5 10:15:32 myhost sshd[1234]: Accepted publickey",
        "<34>1 2024-03-05T10:15:30Z host app 1 - - x",
        "2024-03-05T10:15:30Z INFO started",
        "2024-03-05 10:15:30,123 ERROR boom",
        "2024/03/05 10:15:30 [error] 1#0: x",
        "#Software: Microsoft Internet Information Services 10.0",
        "[    0.000000] Linux version 6.1.0",
        "type=AVC msg=audit(1.2:3): avc: denied",
    ];
    for line in lines {
        for name in ["output", "output.1", "run.out", ".hidden"] {
            assert_eq!(detected(name, line, None), Some("log"), "{name}: {line}");
        }
        assert_eq!(detected("notes.txt", line, None), None, "{line}");
    }
    for line in [
        "",
        "Mar 5 is the day we meet: bring cake",
        "2024-03-05 meeting with the team",
        "2024-03-05 10:15:30 lunch",
        "10:15:30 ERROR only a time",
        "192.0.2.1 localhost",
        "[section]",
        "{\"level\": \"info\"}",
        "Dear all, INFO follows",
    ] {
        assert_eq!(detected("output", line, None), None, "{line}");
    }
}

#[test]
fn detects_by_interpreter() {
    for (first, id) in [
        ("#!/bin/bash", "shell"),
        ("#!/bin/sh -e", "shell"),
        ("#!/usr/bin/env zsh", "shell"),
        ("#!/usr/bin/env python3", "python"),
        ("#!/usr/bin/python3.12", "python"),
        ("#!/usr/bin/env ruby", "ruby"),
        ("#!/usr/bin/perl -w", "perl"),
        ("#!/usr/bin/env pwsh", "powershell"),
        ("#!/usr/bin/make -f", "makefile"),
        ("#!/usr/bin/env Rscript", "r"),
        ("#!/usr/bin/env node", "javascript"),
        ("#!/usr/bin/node --harmony", "javascript"),
        ("#!/usr/bin/env deno run", "javascript"),
        ("#!/usr/bin/env php", "php"),
        ("#!/usr/bin/php -q", "php"),
        ("#!/usr/bin/lua", "lua"),
        ("#!/usr/bin/lua5.4", "lua"),
        ("#!/usr/bin/env luajit", "lua"),
    ] {
        assert_eq!(detected("run", first, None), Some(id), "{first}");
    }
    // The name wins over the `#!` line.
    assert_eq!(detected("a.py", "#!/bin/bash", None), Some("python"));
}

#[test]
fn fence_languages_are_found_by_id_extension_and_alias() {
    use super::language::language_for_info;
    let id = |info| {
        usize::from(language_for_info(info))
            .checked_sub(1)
            .map(|index| languages()[index].id)
    };
    assert_eq!(id("python"), Some("python"));
    assert_eq!(id("PY"), Some("python"));
    assert_eq!(id("{.sh .numberLines}"), Some("shell"));
    assert_eq!(id("bash title=\"x\""), Some("shell"));
    assert_eq!(id("yml"), Some("yaml"));
    assert_eq!(id("docker"), Some("dockerfile"));
    assert_eq!(id("markdown"), None);
    assert_eq!(id("md"), None);
    for (info, language) in [
        ("rust", "rust"),
        ("rs", "rust"),
        ("js", "javascript"),
        ("javascript", "javascript"),
        ("ts", "typescript"),
        ("tsx", "typescript"),
        ("c++", "cpp"),
        ("cpp", "cpp"),
        ("c", "c"),
        ("h", "c"),
        ("cs", "csharp"),
        ("c#", "csharp"),
        ("sql", "sql"),
        ("go", "go"),
        ("golang", "go"),
        ("java", "java"),
        ("kotlin", "kotlin"),
        ("kt", "kotlin"),
        ("swift", "swift"),
        ("dart", "dart"),
        ("php", "php"),
        ("css", "css"),
        ("scss", "scss"),
        ("lua", "lua"),
        ("postgresql", "sql"),
        ("{.rust .numberLines}", "rust"),
        ("rust,ignore", "rust"),
    ] {
        assert_eq!(id(info), Some(language), "{info}");
    }
    assert_eq!(id(""), None);
}

#[test]
fn detects_by_content_type_last() {
    for (content_type, id) in [
        ("text/x-csrc", "c"),
        ("text/x-c++src", "cpp"),
        ("text/rust", "rust"),
        ("text/x-go", "go"),
        ("text/x-java", "java"),
        ("text/x-csharp", "csharp"),
        ("text/javascript", "javascript"),
        ("application/javascript", "javascript"),
        ("text/typescript", "typescript"),
        ("text/x-kotlin", "kotlin"),
        ("text/x-swift", "swift"),
        ("application/x-php", "php"),
        ("text/css", "css"),
        ("text/x-scss", "scss"),
        ("application/sql", "sql"),
        ("text/x-lua", "lua"),
        ("application/sieve", "sieve"),
    ] {
        assert_eq!(detected("data", "", Some(content_type)), Some(id));
    }
    assert_eq!(detected("data", "", Some("application/json")), Some("json"));
    assert_eq!(
        detected("data", "", Some("text/x-diff; charset=utf-8")),
        Some("diff")
    );
    // The name wins over the content type.
    assert_eq!(
        detected("a.toml", "", Some("application/json")),
        Some("toml")
    );
    assert_eq!(detected("data", "", Some("text/plain")), None);
}

#[test]
fn interpreter_of_a_shebang_line() {
    assert_eq!(interpreter("#!/bin/bash"), Some("bash"));
    assert_eq!(interpreter("#!/usr/bin/env python3"), Some("python3"));
    assert_eq!(
        interpreter("#!/usr/bin/env -S python3.12 -u"),
        Some("python3")
    );
    assert_eq!(interpreter("#! /usr/bin/perl -w"), Some("perl"));
    assert_eq!(interpreter("#!/usr/bin/env FOO=1 ruby"), Some("ruby"));
    assert_eq!(interpreter("# not a shebang"), None);
    assert_eq!(interpreter("#!"), None);
}

#[test]
fn detects_by_interpreter_in_a_registry_of_scripts() {
    // The first languages have no interpreter; a table that has one is found.
    static SCRIPTS: [Language; 1] = [Language {
        id: "shell",
        name: "Shell",
        family: Family::KeyValue(&keyvalue::ENV),
        file_names: &[],
        name_prefixes: &[],
        extensions: &["sh"],
        interpreters: &["bash", "sh", "zsh"],
        content_types: &[],
    }];
    let pick = |name, first| detect_in(&SCRIPTS, name, first, None).map(|language| language.id);
    assert_eq!(pick("run", "#!/bin/bash"), Some("shell"));
    assert_eq!(pick("run", "#!/usr/bin/env zsh"), Some("shell"));
    assert_eq!(pick("run", "#!/usr/bin/env python3"), None);
    assert_eq!(pick("run.sh", ""), Some("shell"));
    assert_eq!(pick("run", "echo"), None);
}

#[test]
fn language_ids_and_names_are_unique() {
    let mut ids = std::collections::HashSet::new();
    for language in languages() {
        assert!(ids.insert(language.id), "duplicate id {}", language.id);
        assert_ne!(language.name, "");
        for extension in language.extensions {
            assert!(!extension.starts_with('.') && *extension == extension.to_ascii_lowercase());
        }
    }
}

// ----- helpers of the viewer ---------------------------------------------------

#[test]
fn spans_are_clipped_for_rows_and_matches() {
    let spans = [
        Span {
            start: 0,
            end: 4,
            kind: TokenKind::Key,
        },
        Span {
            start: 6,
            end: 12,
            kind: TokenKind::String,
        },
    ];
    let row = spans_in_row(&spans, 3..9);
    assert_eq!(
        row,
        vec![
            Span {
                start: 0,
                end: 1,
                kind: TokenKind::Key
            },
            Span {
                start: 3,
                end: 6,
                kind: TokenKind::String
            },
        ]
    );
    let cut = without_range(&spans, 2..8);
    assert_eq!(
        cut,
        vec![
            Span {
                start: 0,
                end: 2,
                kind: TokenKind::Key
            },
            Span {
                start: 8,
                end: 12,
                kind: TokenKind::String
            },
        ]
    );
    let split = without_range(
        &[Span {
            start: 0,
            end: 10,
            kind: TokenKind::Comment,
        }],
        3..5,
    );
    assert_eq!(split.len(), 2);
    assert_eq!((split[0].end, split[1].start), (3, 5));
}

// ----- properties ----------------------------------------------------------------

/// Pieces that exercise the lexers: quotes, comment markers, brackets, numbers,
/// timestamps, levels, escapes and some non-ASCII text.
const FRAGMENTS: &[&str] = &[
    "<script>",
    "</script>",
    "<style>",
    "</style",
    "<script type=",
    "type",
    "importmap",
    "text/x",
    "`",
    "\"",
    "'",
    "\"\"\"",
    "'''",
    "#",
    ";",
    "//",
    "/*",
    "*/",
    "[",
    "]",
    "[[",
    "]]",
    "{",
    "}",
    "(",
    ")",
    ":",
    "=",
    "==",
    "-",
    "---",
    "...",
    "+",
    "@@",
    "@@ -1,2 +3,4 @@",
    "|",
    ">",
    "\\",
    "\\\\",
    "$",
    "${",
    "$HOME",
    "&a",
    "*a",
    "!!str",
    "<<",
    ",",
    ".",
    " ",
    "  ",
    "\t",
    "\r",
    "\0",
    "1",
    "42",
    "0x1F",
    "1e-5",
    "-1",
    "true",
    "null",
    "key",
    "é",
    "żółć",
    "\u{fffd}",
    "\u{1F600}",
    "2024-01-02T03:04:05Z",
    "03:04:05",
    "Jan  2 03:04:05",
    "127.0.0.1",
    "::1",
    "fe80::1",
    "ERROR",
    "warn",
    "INFO",
    "DEBUG",
    "(II)",
    "(EE)",
    "[ALPM]",
    "sshd[1]:",
    "E:",
    "dword:",
    "export ",
    "REM",
    "Windows Registry Editor",
    "<<",
    "<<-",
    "<<EOF",
    "<<'EOF'",
    "<<~TEXT",
    "EOF",
    "TEXT",
    "<!--",
    "-->",
    "<![CDATA[",
    "]]>",
    "<?xml",
    "?>",
    "</",
    "/>",
    "<a href=\"x\">",
    "<script>",
    "</script>",
    "<style>",
    "```",
    "~~~",
    "```python",
    "```sh",
    "=begin",
    "=end",
    "=cut",
    "=pod",
    "@\"",
    "\"@",
    "@'",
    "'@",
    "''",
    "<#",
    "#>",
    "$(",
    "$((",
    "))",
    "%1",
    "%%i",
    "!x!",
    "`",
    "&amp;",
    "&#x41;",
    "**",
    "__",
    "[a](b)",
    "![",
    "|",
    "\"\"",
    "REM ",
    "::",
    ":label",
    "msgid ",
    "#, ",
    "00:01:02,500",
    "def ",
    "\\",
    "r#\"",
    "\"#",
    "R\"x(",
    ")x\"",
    "`",
    "${",
    "}",
    "/re/g",
    "--[[",
    "]]",
    "--[==[",
    "]==]",
    "[=[",
    "$$",
    "$a$",
    "<<<EOT",
    "#[",
    "#include <a>",
    "@\"",
    "<?php",
    "?>",
    "url(",
    "$x: 1;",
    "#{",
    "{",
    "'a'",
    "'\\''",
    "/",
    "return ",
    "text:",
    ":contains",
    "\n.",
    "${a}",
    "1K",
    "\"GET ",
    " HTTP/1.1\" 200 ",
    " - - [05/Mar/2024:10:15:30 +0000] ",
    "<34>1 ",
    "[a b=\"",
    "#Fields: date sc-status",
    "#Fields: ",
    "audit(",
    "msg=",
    "type=",
    "level=",
    "Return value 3",
    "{\"level\":",
    "E0305 10:15:30.1 1 a.go:2] ",
    "E/Tag( 1): ",
    "03-05 10:15:30.123  1  2 E T: ",
    "web-1  | ",
    " stdout F ",
    "1:M 05 Mar 2024 10:15:30.1 * ",
    "Mar 05, 2024 3:04:05 PM",
    "Tue Mar  5 10:15:30 2024",
    "  File \"a\", line 1, in f",
    "    at f (a.js:1:2)",
    "\tat ",
    ".go:1 ",
    "panicked at ",
    "Call Trace:",
    "+0x",
    "::",
    "PS C>",
    "At line:",
    "\u{1b}[",
    "com.example.FooError: ",
    "[UFW BLOCK]",
    "[core:error]",
    ", Info  ",
    "|install|",
    "Content-Type: multipart/mixed; boundary=a",
    "Content-Type: message/rfc822",
    "Content-Transfer-Encoding: base64",
    " boundary=\"b c\"",
    "Subject:",
    "boundary=",
    "--a",
    "--a--",
    "--b c",
    "-- ",
    "> >",
    "",
];

fn line_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::collection::vec(prop::sample::select(FRAGMENTS), 0..24)
            .prop_map(|parts| parts.concat()),
        1 => "[ -~]{0,60}",
        1 => "\\PC{0,40}",
    ]
}

fn text_strategy() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(line_strategy(), 0..12)
}

fn state_is_valid(state: &LexState) -> bool {
    if !matches!(state.sep, 0 | b',' | b';' | b'\t' | b'|') {
        return false;
    }
    match state.carry {
        Carry::String => matches!(state.quote, b'"' | b'\'' | b'`' | b'[' | b'$'),
        Carry::Block => state.depth >= 1,
        Carry::Hunk => state.indent > 0 || state.aux > 0,
        Carry::Fence => state.fence_len >= 3 && matches!(state.fence, b'`' | b'~'),
        Carry::Heredoc => !state.word.as_bytes().is_empty(),
        Carry::Raw => {
            (1..=5).contains(&state.raw)
                && match state.embed {
                    Carry::None => true,
                    Carry::Block => state.depth >= 1,
                    Carry::String => matches!(state.quote, b'"' | b'\'' | b'`'),
                    _ => false,
                }
        }
        Carry::None | Carry::Continuation | Carry::Scalar | Carry::Tag => true,
    }
}

fn check_spans(line: &str, spans: &[Span]) {
    let mut previous_end = 0;
    for span in spans {
        assert!(span.start < span.end, "empty span {span:?}");
        assert!(span.start as usize >= previous_end, "overlap {span:?}");
        assert!(span.end as usize <= line.len(), "past the line {span:?}");
        assert!(
            line.is_char_boundary(span.start as usize),
            "{span:?} in {line:?}"
        );
        assert!(
            line.is_char_boundary(span.end as usize),
            "{span:?} in {line:?}"
        );
        previous_end = span.end as usize;
    }
    assert!(spans.len() <= MAX_SPANS_PER_LINE);
}

/// Lexes the whole text; returns the spans and the state before every line.
fn lex_all(highlighter: Highlighter, lines: &[String]) -> (Vec<Vec<Span>>, Vec<LexState>) {
    let mut state = Highlighter::initial_state();
    let mut all = Vec::new();
    let mut states = Vec::new();
    for line in lines {
        states.push(state);
        let mut spans = Vec::new();
        state = highlighter.lex_line(line, state, &mut spans);
        check_spans(line, &spans);
        assert!(
            state_is_valid(&state),
            "invalid state {state:?} after {line:?}"
        );
        all.push(spans);
    }
    (all, states)
}

proptest! {
    #[test]
    fn any_name_and_first_line_is_detected_without_failing(
        name in "[a-zA-Z0-9._/\\ -]{0,40}|\\PC{0,20}",
        first in line_strategy(),
    ) {
        let _ = detect(&name, &first, None);
    }

    #[test]
    fn any_text_lexes_within_the_line_and_ends_in_a_valid_state(lines in text_strategy()) {
        for language in languages() {
            lex_all(language.highlighter(), &lines);
        }
    }

    #[test]
    fn lexing_from_a_saved_state_equals_lexing_from_the_start(
        lines in text_strategy(),
        split in 0usize..12,
    ) {
        for language in languages() {
            let highlighter = language.highlighter();
            let (all, states) = lex_all(highlighter, &lines);
            let split = split.min(lines.len());
            let mut state = states.get(split).copied().unwrap_or_default();
            for (offset, line) in lines[split..].iter().enumerate() {
                let mut spans = Vec::new();
                state = highlighter.lex_line(line, state, &mut spans);
                prop_assert_eq!(&spans, &all[split + offset], "{} line {}", language.id, split + offset);
            }
        }
    }

    #[test]
    fn long_lines_stay_bounded(
        piece in prop::sample::select(FRAGMENTS),
        count in 1usize..6000,
    ) {
        let line = piece.repeat(count);
        for language in languages() {
            let mut spans = Vec::new();
            let state = language.highlighter().lex_line(&line, Highlighter::initial_state(), &mut spans);
            check_spans(&line, &spans);
            prop_assert!(state_is_valid(&state));
        }
    }
}

#[test]
fn pathological_lines_finish() {
    // Unclosed quotes, colons and dots over a whole 64 KiB line.
    for piece in [
        "a:",
        "'a ",
        "\"\\\"",
        "1.",
        "[",
        "{a:",
        "a=",
        "(I",
        "<a",
        "[a ",
        "0:",
        "<script></script>",
        "</script",
        "<style>a{",
        "<script type= ",
        "${a",
        "text: ",
        "\"GET ",
        "[a b=\"",
        "audit(",
        "a.b::",
        "{\"level\":",
        "    at (",
        "<1>1 - - - - - [x k=\"v\" ",
        "Content-Type: boundary=\"",
        "Content-Type:;\\",
        "> ",
        "--a",
        "level=",
        "00:00:00 ",
    ] {
        let line = piece.repeat(65_536 / piece.len());
        for language in languages() {
            let mut spans = Vec::new();
            language
                .highlighter()
                .lex_line(&line, Highlighter::initial_state(), &mut spans);
            check_spans(&line, &spans);
        }
    }
}

#[test]
fn spans_beyond_the_cap_are_dropped_but_the_state_is_exact() {
    // A line of 10 000 alternating numbers and commas: more spans than the cap.
    let line = "1,".repeat(10_000);
    let json = lang("json").highlighter();
    let mut spans = Vec::new();
    json.lex_line(&line, Highlighter::initial_state(), &mut spans);
    assert_eq!(spans.len(), MAX_SPANS_PER_LINE);
    // A comment opened after the cap is still carried.
    let line = format!("{}/* open", "1,".repeat(10_000));
    let state =
        lang("jsonc")
            .highlighter()
            .lex_line(&line, Highlighter::initial_state(), &mut Vec::new());
    assert_eq!(state.carry, Carry::Block);
}

#[test]
fn an_overlong_line_is_left_alone() {
    let line = "a".repeat(MAX_LINE_BYTES + 1);
    let state = LexState {
        carry: Carry::Block,
        depth: 1,
        ..LexState::default()
    };
    let mut spans = Vec::new();
    let next = lang("jsonc")
        .highlighter()
        .lex_line(&line, state, &mut spans);
    assert_eq!(spans.len(), 0);
    assert_eq!(next, state);
}

// ----- speed ---------------------------------------------------------------------

/// Lines of the shapes a log mixes, for the benchmark.
const BENCH_LINES: &[&str] = &[
    "2024-03-05T10:15:30.123Z INFO  server started on 127.0.0.1:8080 pid=4242",
    "2024-03-05 10:15:31,456 ERROR [main] com.example.app.Store - failed to open \"/var/db/file\"",
    "Mar  5 10:15:32 myhost sshd[1234]: Accepted publickey for demo from 192.0.2.20 port 50522 ssh2",
    "192.0.2.7 - - [05/Mar/2024:10:15:30 +0000] \"GET /index.html?q=1 HTTP/1.1\" 200 5120 \"https://example.com/\" \"Mozilla/5.0 (X11; Linux x86_64)\"",
    "2024/03/05 10:15:30 [error] 1234#0: *5 open() \"/srv/x\" failed (2: No such file), client: 192.0.2.1",
    "[   12.345678] usb 1-1: new high-speed USB device number 2 using xhci_hcd",
    "\tat com.example.app.Store.open(Store.java:42)",
    "{\"time\":\"2024-03-05T10:15:30Z\",\"level\":\"warn\",\"msg\":\"slow request\",\"ms\":1532,\"ok\":false}",
    "2024-03-05 10:15:31, Info                  CBS    Loaded Servicing Stack v10.0.1",
    "ts=2024-03-05T10:15:30Z level=info msg=\"request done\" status=200 path=/api/v1/items",
    "just a plain sentence without anything to colour in it, as programs print them",
];

/// Lines per second of the log lexer. Run with a release build:
/// `cargo test --release -p lcmd-core log_lexer_speed -- --ignored --nocapture`.
/// A debug build, where the figures say nothing, lexes the same lines a
/// hundredth as often.
#[test]
#[ignore = "benchmark, run by hand with a release build"]
fn log_lexer_speed() {
    let highlighter = lang("log").highlighter();
    let fraction = if cfg!(debug_assertions) { 100 } else { 1 };
    let run = |name: &str, lines: &[String], rounds: usize| {
        let rounds = (rounds / fraction).max(1);
        let bytes: usize = lines.iter().map(|line| line.len() + 1).sum();
        let mut spans = Vec::new();
        let mut best = f64::MAX;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let mut state = Highlighter::initial_state();
            for _ in 0..rounds {
                for line in lines {
                    spans.clear();
                    state = highlighter.lex_line(line, state, &mut spans);
                    std::hint::black_box(&spans);
                }
            }
            best = best.min(start.elapsed().as_secs_f64());
        }
        #[allow(clippy::cast_precision_loss)]
        let (count, size) = ((lines.len() * rounds) as f64, (bytes * rounds) as f64);
        println!(
            "{name}: {:.0} lines/s, {:.0} MB/s, {best:.3} s",
            count / best,
            size / best / 1e6
        );
    };
    let mixed: Vec<String> = BENCH_LINES.iter().map(|&line| line.to_owned()).collect();
    let size: usize = mixed.iter().map(|line| line.len() + 1).sum();
    run("100 MB mixed", &mixed, 100_000_000 / size);
    for line in &mixed {
        let name: String = line.chars().take(24).collect();
        run(&format!("  {name:?}"), std::slice::from_ref(line), 100_000);
    }
    let long: Vec<String> = [
        BENCH_LINES.join(" "),
        "word and more words ".to_owned(),
        "a=1 [x] 10.0.0.1 12:00:01 ".to_owned(),
        "\"abc ".to_owned(),
    ]
    .iter()
    .map(|piece| piece.repeat(65_536 / piece.len()))
    .collect();
    run("64 KiB lines", &long, 400);
}

#[test]
fn json_lines_without_an_extension_are_told_by_their_content() {
    let id = |path: &str, sample: &str| {
        super::detect_json_lines(path, sample.as_bytes()).map(|language| language.id)
    };
    let lines = "{\"level\":\"info\",\"msg\":\"a } {\"}\n\n{\"level\":\"error\"}\n";
    for path in [
        "events",
        "/tmp/out/container.out",
        "app-20240305",
        ".history",
    ] {
        assert_eq!(id(path, lines), Some("jsonl"), "{path}");
    }
    assert_eq!(id("events", "{}\r\n{\"a\":[{}]}\r\n"), Some("jsonl"));
    // A name that says something else keeps its own answer.
    assert_eq!(id("events.txt", lines), None);
    // Ordinary JSON: indented, one line, or not an object at all.
    for sample in [
        "{\n  \"a\": 1\n}\n",
        "{\"a\":1}\n",
        "{\"a\":1}",
        "[{\"a\":1},\n{\"a\":2}]\n",
        "{\"a\":1},\n{\"a\":2}\n",
        "{\"a\":\n{\"b\":1}}\n",
        "{ echo; }\n{ echo; }\n",
        "{\"a\":\"}\\\"\n{\"b\":1}\n",
        "",
    ] {
        assert_eq!(id("events", sample), None, "{sample:?}");
    }
}
