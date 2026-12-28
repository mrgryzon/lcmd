//! `cargo xtask i18n extract|check|compile|merge-data`: the gettext catalog tooling.
//!
//! - `extract` writes `po/lcmd.pot` from the Rust sources (an own extractor, see
//!   below), the generated `GtkBuilder` files `crates/lcmd-app/ui/generated/*.ui`
//!   and the desktop entry and `AppStream` metainfo (`i18n_data.rs`).
//! - `check` verifies that `po/lcmd.pot` is up to date and that every
//!   `po/<lang>.po` is valid (`msgfmt -c --check-format`, placeholders of the
//!   messages, `po/LINGUAS`) and that no message says "directory" where the app
//!   says "folder" ([`folder_wording_problems`]). It is what CI runs.
//! - `compile [--out DIR]` compiles the languages listed in `po/LINGUAS` into
//!   `DIR/<lang>/LC_MESSAGES/lcmd.mo` (default `target/share/locale`) with the
//!   pure-Rust compiler of `crates/lcmd-app/build/mo.rs` (no `msgfmt` needed).
//!   For packaging; a development build compiles its own catalogs (`build.rs`).
//! - `merge-data OUTDIR` writes the desktop entry and the metainfo with the
//!   translations of `po/<lang>.po` added (see `i18n_data.rs`); every package
//!   installs these instead of the files in `data/`.
//!
//! GNU `xgettext` (0.23, as in the development image) cannot read Rust, so the
//! Rust sources are scanned here: the files are tokenised with `proc-macro2`
//! and every call of one of the [`KEYWORDS`] with string literals as its message
//! arguments is collected, including calls inside macros (`format!(…)`). A
//! `// Translators: …` comment block directly above the line of the call becomes
//! a translator comment. `xgettext` handles the `.ui` files and
//! `msgcat` merges the results. The strings of the desktop entry and the metainfo
//! are read by `i18n_data.rs`.

use anyhow::{Context, Result, anyhow, bail};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::i18n_data;

/// The `.po` to `.mo` compiler shared with `crates/lcmd-app/build.rs`.
#[path = "../../lcmd-app/build/mo.rs"]
mod mo;

const POT: &str = "po/lcmd.pot";
const LINGUAS: &str = "po/LINGUAS";
const DOMAIN: &str = "lcmd";
const UI_DIR: &str = "crates/lcmd-app/ui/generated";
const DEFAULT_OUT: &str = "target/share/locale";

// The app says "folder", never "directory". These are the only exceptions.

/// Messages in this context are search synonyms of the command palette: people
/// do type "directory".
const SEARCH_TERMS_CONTEXT: &str = "command search terms";

/// Names of structures inside archives and disk images, as their format
/// specifications call them. Only these words are exempt, not the whole message.
const ON_DISK_TERMS: &[&str] = &[
    "grain directory",                    // VMDK, seSparse, vmfsSparse
    "ZIP directory",                      // ZIP central directory
    "directory record",                   // ISO 9660
    "relocated directory",                // ISO 9660 Rock Ridge
    "disc image director",                // ISO 9660 directory tree ("directory", "directories")
    "disc image root is not a directory", // ISO 9660 root directory
    "directory entry",                    // FAT and exFAT ("directory entry set")
    "directory entries",                  // FAT and exFAT
];

/// Whole messages that keep the word.
const DIRECTORY_MESSAGES: &[&str] = &[
    // Desktop entry keywords: search synonyms.
    "file;files;folder;directory;manager;commander;dual-pane;explorer;",
    // The values of the scripting field `kind`, which are identifiers.
    "file, directory, symlink or special",
    // Release notes of a published version (`data/*.metainfo.xml`).
    "Faster folders on Windows and in big directories, and many fixes.",
];

/// What a keyword's arguments mean, by position (0-based).
#[derive(Clone, Copy)]
struct Keyword {
    name: &'static str,
    /// Position of the context, if any.
    context: Option<usize>,
    msgid: usize,
    plural: Option<usize>,
}

const KEYWORDS: &[Keyword] = &[
    Keyword::new("gettext", None, 0, None),
    Keyword::new("pgettext", Some(0), 1, None),
    Keyword::new("ngettext", None, 0, Some(1)),
    Keyword::new("npgettext", Some(0), 1, Some(2)),
    // Markers of strings that are translated later (`lcmd_core::n_!`).
    Keyword::new("n_", None, 0, None),
    Keyword::new("nc_", Some(0), 1, None),
    Keyword::new("nn_", None, 0, Some(1)),
    // `lcmd_core::plural::plural(count, one, other)` and `plural_len`.
    Keyword::new("plural", None, 1, Some(2)),
    Keyword::new("plural_len", None, 1, Some(2)),
];

impl Keyword {
    const fn new(
        name: &'static str,
        context: Option<usize>,
        msgid: usize,
        plural: Option<usize>,
    ) -> Self {
        Self {
            name,
            context,
            msgid,
            plural,
        }
    }

    fn needed(self) -> usize {
        [Some(self.msgid), self.context, self.plural]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(0)
            + 1
    }
}

#[derive(Default)]
struct Entry {
    plural: Option<String>,
    comments: Vec<String>,
    files: Vec<String>,
}

type Catalog = BTreeMap<(Option<String>, String), Entry>;

pub fn run(args: &[String]) -> Result<()> {
    let root = std::env::current_dir().context("could not locate the workspace")?;
    match args.first().map(String::as_str) {
        Some("extract") if args.len() == 1 => extract(&root),
        Some("check") if args.len() == 1 => check(&root),
        Some("compile") => {
            let out = match &args[1..] {
                [] => root.join(DEFAULT_OUT),
                [flag, dir] if flag == "--out" => PathBuf::from(dir),
                _ => bail!("usage: cargo xtask i18n compile [--out DIR]"),
            };
            compile(&root, &out)
        }
        Some("merge-data") => match &args[1..] {
            [dir] => i18n_data::merge(&root, Path::new(dir)),
            _ => bail!("usage: cargo xtask i18n merge-data OUTDIR"),
        },
        _ => bail!("usage: cargo xtask i18n <extract|check|compile [--out DIR]|merge-data OUTDIR>"),
    }
}

fn extract(root: &Path) -> Result<()> {
    let text = generate_pot(root)?;
    fs::create_dir_all(root.join("po"))?;
    fs::write(root.join(POT), text)?;
    println!("updated {POT}");
    Ok(())
}

fn check(root: &Path) -> Result<()> {
    let mut problems = Vec::new();
    let fresh = generate_pot(root)?;
    match fs::read_to_string(root.join(POT)) {
        Ok(current) if comparable(&current) == comparable(&fresh) => {}
        Ok(_) => problems.push(format!(
            "{POT} is out of date: run `cargo xtask i18n extract` and commit it"
        )),
        Err(_) => problems.push(format!("{POT} is missing: run `cargo xtask i18n extract`")),
    }
    problems.extend(folder_wording_problems(&fresh));
    let linguas = read_linguas(root)?;
    let mut on_disk = Vec::new();
    for entry in fs::read_dir(root.join("po"))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "po")
            && let Some(code) = path.file_stem().and_then(|stem| stem.to_str())
        {
            on_disk.push(code.to_owned());
        }
    }
    on_disk.sort();
    for code in &linguas {
        if !on_disk.contains(code) {
            problems.push(format!(
                "{LINGUAS} lists {code}, but po/{code}.po is missing"
            ));
        }
    }
    for code in &on_disk {
        if !linguas.contains(code) {
            problems.push(format!("po/{code}.po is not listed in {LINGUAS}"));
        }
        let po = root.join("po").join(format!("{code}.po"));
        let output = Command::new("msgfmt")
            .args(["-c", "--check-format", "--check-header", "-o", "/dev/null"])
            .arg(&po)
            .output()
            .context("failed to run msgfmt (package gettext)")?;
        if !output.status.success() {
            problems.push(format!(
                "po/{code}.po: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let text = fs::read_to_string(&po)?;
        problems.extend(
            placeholder_problems(&text)
                .into_iter()
                .map(|problem| format!("po/{code}.po: {problem}")),
        );
        if linguas.contains(code) {
            problems.extend(header_problems(code, &text));
        }
    }
    problems.extend(
        i18n_data::check(root)?
            .into_iter()
            .map(|problem| format!("{problem} (desktop entry or metainfo)")),
    );
    if problems.is_empty() {
        println!(
            "i18n: {POT} is up to date, {} language(s) are valid",
            on_disk.len()
        );
        Ok(())
    } else {
        for problem in &problems {
            eprintln!("i18n: {problem}");
        }
        bail!("i18n check failed");
    }
}

/// Messages of the catalog that say "directory" or "directories" outside the
/// exceptions above. Placeholder names such as `{directory}` do not count.
fn folder_wording_problems(pot: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for block in pot.split("\n\n") {
        let mut context = String::new();
        let mut ids: Vec<String> = Vec::new();
        // Where the continuation lines of the current string belong.
        let mut target: Option<&mut String> = None;
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("msgctxt ") {
                context = unquote(rest);
                target = Some(&mut context);
            } else if let Some(rest) = line
                .strip_prefix("msgid ")
                .or_else(|| line.strip_prefix("msgid_plural "))
            {
                ids.push(unquote(rest));
                target = ids.last_mut();
            } else if line.starts_with('"') {
                if let Some(text) = target.as_deref_mut() {
                    text.push_str(&unquote(line));
                }
            } else {
                target = None;
            }
        }
        if context == SEARCH_TERMS_CONTEXT {
            continue;
        }
        for id in ids {
            if DIRECTORY_MESSAGES.contains(&id.as_str()) {
                continue;
            }
            let mut text = id.clone();
            for name in placeholders(&id) {
                text = text.replace(&format!("{{{name}}}"), "");
            }
            for term in ON_DISK_TERMS {
                text = text.replace(term, "");
            }
            let text = text.to_lowercase();
            if text.contains("directory") || text.contains("directories") {
                problems.push(format!(
                    "say \"folder\", not \"directory\": {id:?} (exceptions: crates/xtask/src/i18n.rs)"
                ));
            }
        }
    }
    problems
}

/// The catalog without what changes without a change of the messages.
fn comparable(pot: &str) -> String {
    pot.lines()
        .filter(|line| !line.starts_with("\"POT-Creation-Date:"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn read_linguas(root: &Path) -> Result<Vec<String>> {
    let text =
        fs::read_to_string(root.join(LINGUAS)).with_context(|| format!("reading {LINGUAS}"))?;
    let mut codes = text
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .flat_map(str::split_whitespace)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    codes.sort();
    codes.dedup();
    Ok(codes)
}

/// Compiles the languages of `po/LINGUAS` (relative to the current directory,
/// the workspace root) into `out`; nothing happens without languages.
pub fn compile_languages(out: &Path) -> Result<()> {
    let root = std::env::current_dir().context("could not locate the workspace")?;
    if read_linguas(&root)?.is_empty() {
        return Ok(());
    }
    compile(&root, out)
}

fn compile(root: &Path, out: &Path) -> Result<()> {
    let languages = read_linguas(root)?;
    for code in &languages {
        let directory = out.join(code).join("LC_MESSAGES");
        fs::create_dir_all(&directory)?;
        let po = root.join("po").join(format!("{code}.po"));
        let text = fs::read_to_string(&po).with_context(|| format!("reading {}", po.display()))?;
        let data = mo::compile(&text).map_err(|error| anyhow!("{}: {error}", po.display()))?;
        fs::write(directory.join(format!("{DOMAIN}.mo")), data)?;
    }
    println!(
        "compiled {} language(s) into {}",
        languages.len(),
        out.display()
    );
    Ok(())
}

// ---- extraction ----

fn generate_pot(root: &Path) -> Result<String> {
    let mut catalog = Catalog::new();
    let mut files = Vec::new();
    for crate_dir in [
        "lcmd-vfs",
        "lcmd-plugin-host",
        "lcmd-formats",
        "lcmd-core",
        "lcmd-gio",
        "lcmd-cloud",
        "lcmd-ftp",
        "lcmd-sftp",
        "lcmd-app",
    ] {
        collect_sources(&root.join("crates").join(crate_dir).join("src"), &mut files)?;
    }
    files.sort();
    for file in &files {
        let relative = file
            .strip_prefix(root)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let source = fs::read_to_string(file).with_context(|| format!("reading {relative}"))?;
        scan_source(&source, &relative, &mut catalog)
            .with_context(|| format!("extracting from {relative}"))?;
    }
    for message in i18n_data::messages(root)? {
        let entry = catalog.entry((None, message.msgid)).or_default();
        if !entry.files.iter().any(|f| f == message.file) {
            entry.files.push(message.file.to_owned());
        }
        if !entry.comments.contains(&message.comment) {
            entry.comments.push(message.comment);
        }
    }
    let rust = render(&catalog);
    let work = std::env::temp_dir().join(format!("lcmd-i18n-{}", std::process::id()));
    fs::create_dir_all(&work)?;
    let result = merge_with_xgettext(root, &work, &rust);
    let _ = fs::remove_dir_all(&work);
    result
}

fn collect_sources(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "tests" && name != "generated" {
                collect_sources(&path, files)?;
            }
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && !name.ends_with("_tests.rs")
            && name != "tests.rs"
            && name != "test_input.rs"
        {
            files.push(path);
        }
    }
    Ok(())
}

fn scan_source(source: &str, file: &str, catalog: &mut Catalog) -> Result<()> {
    let tokens: TokenStream = source
        .parse()
        .map_err(|error| anyhow::anyhow!("cannot tokenise: {error}"))?;
    let lines = source.lines().collect::<Vec<_>>();
    walk(tokens, &lines, file, catalog)
}

fn walk(tokens: TokenStream, lines: &[&str], file: &str, catalog: &mut Catalog) -> Result<()> {
    let trees = tokens.into_iter().collect::<Vec<_>>();
    let mut index = 0;
    while index < trees.len() {
        if is_test_attribute(&trees, index) {
            index = skip_item(&trees, index + 2);
            continue;
        }
        if let TokenTree::Ident(ident) = &trees[index]
            && let Some(keyword) = KEYWORDS.iter().find(|k| ident == k.name)
        {
            // `name(…)` or `name!(…)`.
            let mut next = index + 1;
            if matches!(trees.get(next), Some(TokenTree::Punct(p)) if p.as_char() == '!') {
                next += 1;
            }
            if let Some(TokenTree::Group(group)) = trees.get(next)
                && group.delimiter() == Delimiter::Parenthesis
                && !preceded_by_fn(&trees, index)
            {
                collect_call(
                    *keyword,
                    ident.span().start().line,
                    group.stream(),
                    lines,
                    file,
                    catalog,
                )?;
            }
        }
        if let TokenTree::Group(group) = &trees[index] {
            walk(group.stream(), lines, file, catalog)?;
        }
        index += 1;
    }
    Ok(())
}

fn preceded_by_fn(trees: &[TokenTree], index: usize) -> bool {
    index > 0 && matches!(&trees[index - 1], TokenTree::Ident(i) if i == "fn" || i == "macro_rules")
}

/// `#[cfg(test)]` or `#[test]` at `index`.
fn is_test_attribute(trees: &[TokenTree], index: usize) -> bool {
    let (Some(TokenTree::Punct(hash)), Some(TokenTree::Group(group))) =
        (trees.get(index), trees.get(index + 1))
    else {
        return false;
    };
    if hash.as_char() != '#' || group.delimiter() != Delimiter::Bracket {
        return false;
    }
    let text = group.stream().to_string().replace(' ', "");
    text == "cfg(test)" || text == "test"
}

/// The index after the item that starts at `from`: after its braces, or after
/// the next `;`.
fn skip_item(trees: &[TokenTree], from: usize) -> usize {
    let mut index = from;
    while index < trees.len() {
        match &trees[index] {
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => return index + 1,
            TokenTree::Punct(p) if p.as_char() == ';' => return index + 1,
            _ => index += 1,
        }
    }
    index
}

fn collect_call(
    keyword: Keyword,
    line: usize,
    arguments: TokenStream,
    lines: &[&str],
    file: &str,
    catalog: &mut Catalog,
) -> Result<()> {
    let mut args: Vec<Vec<TokenTree>> = vec![Vec::new()];
    for tree in arguments {
        match &tree {
            TokenTree::Punct(p) if p.as_char() == ',' => args.push(Vec::new()),
            _ => args.last_mut().expect("starts non-empty").push(tree),
        }
    }
    if args.len() < keyword.needed() {
        return Ok(());
    }
    let literal = |position: usize| -> Option<String> {
        match args.get(position)?.as_slice() {
            [TokenTree::Literal(literal)] => unescape_literal(&literal.to_string()),
            _ => None,
        }
    };
    let Some(msgid) = literal(keyword.msgid) else {
        // A call with a variable message (a helper's own definition, say).
        return Ok(());
    };
    let context = match keyword.context {
        Some(position) => match literal(position) {
            Some(context) => Some(context),
            None => return Ok(()),
        },
        None => None,
    };
    let plural = match keyword.plural {
        Some(position) => match literal(position) {
            Some(plural) => Some(plural),
            None => return Ok(()),
        },
        None => None,
    };
    if msgid.is_empty() {
        bail!("{file}:{line}: empty message");
    }
    let entry = catalog.entry((context, msgid)).or_default();
    if let Some(plural) = plural {
        match &entry.plural {
            Some(existing) if *existing != plural => {
                bail!("{file}:{line}: the message has two different plural forms");
            }
            _ => entry.plural = Some(plural),
        }
    }
    if !entry.files.iter().any(|f| f == file) {
        entry.files.push(file.to_owned());
    }
    if let Some(comment) = translator_comment(lines, line)
        && !entry.comments.contains(&comment)
    {
        entry.comments.push(comment);
    }
    Ok(())
}

/// The `// Translators: …` block directly above (1-based) `line`, joined with
/// spaces, or the comment after the code on that line.
fn translator_comment(lines: &[&str], line: usize) -> Option<String> {
    let mut block = Vec::new();
    let mut at = line.checked_sub(1)?; // index of the line above
    while at > 0 {
        let text = lines.get(at - 1)?.trim();
        let Some(comment) = text.strip_prefix("//") else {
            break;
        };
        if comment.starts_with('/') || comment.starts_with('!') {
            break;
        }
        block.push(comment.trim());
        at -= 1;
    }
    block.reverse();
    let start = block
        .iter()
        .position(|text| text.starts_with("Translators:"))?;
    Some(block[start..].join(" "))
}

/// The value of a Rust string literal token (`"…"`, `r"…"`, `r#"…"#`), or
/// `None` for other literals.
fn unescape_literal(literal: &str) -> Option<String> {
    if let Some(raw) = literal.strip_prefix('r') {
        let hashes = raw.chars().take_while(|c| *c == '#').count();
        let inner = raw[hashes..].strip_prefix('"')?;
        let inner = inner.strip_suffix(&format!("\"{}", "#".repeat(hashes)))?;
        return Some(inner.to_owned());
    }
    let inner = literal.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            'x' => {
                let hex = [chars.next()?, chars.next()?].iter().collect::<String>();
                out.push(char::from(u8::from_str_radix(&hex, 16).ok()?));
            }
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut hex = String::new();
                loop {
                    match chars.next()? {
                        '}' => break,
                        '_' => {}
                        digit => hex.push(digit),
                    }
                }
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            '\n' | '\r' => {
                // A line continuation skips the newline and the indentation.
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

// ---- output ----

fn po_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render(catalog: &Catalog) -> String {
    let mut out = String::from(concat!(
        "msgid \"\"\nmsgstr \"\"\n",
        "\"Project-Id-Version: lcmd\\n\"\n",
        "\"Content-Type: text/plain; charset=UTF-8\\n\"\n",
        "\"Content-Transfer-Encoding: 8bit\\n\"\n\n",
    ));
    for ((context, msgid), entry) in catalog {
        for comment in &entry.comments {
            let _ = writeln!(out, "#. {comment}");
        }
        let mut files = entry.files.clone();
        files.sort();
        let _ = writeln!(out, "#: {}", files.join(" "));
        if let Some(context) = context {
            let _ = writeln!(out, "msgctxt {}", po_string(context));
        }
        let _ = writeln!(out, "msgid {}", po_string(msgid));
        if let Some(plural) = &entry.plural {
            let _ = writeln!(out, "msgid_plural {}", po_string(plural));
            let _ = writeln!(out, "msgstr[0] \"\"\nmsgstr[1] \"\"");
        } else {
            let _ = writeln!(out, "msgstr \"\"");
        }
        out.push('\n');
    }
    out
}

/// Adds the `.ui` messages and normalises the result with
/// `msgcat` (sorted, file names without line numbers, so that unrelated edits
/// do not change the catalog).
fn merge_with_xgettext(root: &Path, work: &Path, rust: &str) -> Result<String> {
    let rust_pot = work.join("rust.pot");
    fs::write(&rust_pot, rust)?;
    let mut inputs = vec![rust_pot];

    let mut ui = fs::read_dir(root.join(UI_DIR))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "ui"))
        .collect::<Vec<_>>();
    ui.sort();
    let ui_pot = work.join("ui.pot");
    run_tool(
        Command::new("xgettext")
            .current_dir(root)
            .args([
                "--language=Glade",
                "--from-code=UTF-8",
                "--add-location=file",
            ])
            .args(["--no-wrap", "--add-comments", "-o"])
            .arg(&ui_pot)
            .args(
                ui.iter()
                    .map(|path| path.strip_prefix(root).unwrap_or(path)),
            ),
        "xgettext (.ui files)",
    )?;
    inputs.push(ui_pot);

    let merged = work.join("merged.pot");
    run_tool(
        Command::new("msgcat")
            .args([
                "--sort-output",
                "--add-location=file",
                "--no-wrap",
                "--use-first",
                "-o",
            ])
            .arg(&merged)
            .args(&inputs),
        "msgcat",
    )?;
    let text = fs::read_to_string(&merged)?;
    // msgcat keeps the header of the first input; give it a stable form.
    Ok(text)
}

fn run_tool(command: &mut Command, description: &str) -> Result<()> {
    let output = command
        .output()
        .with_context(|| format!("failed to run {description} (package gettext)"))?;
    if !output.status.success() {
        bail!(
            "{description} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

// ---- header checks ----

/// The shipped languages: code, English name and the gettext `Plural-Forms`
/// rule (GNU gettext manual table). Adding a language to `po/LINGUAS` needs a
/// row here; `cargo xtask i18n check` fails for a language without one.
const LANGUAGES: &[(&str, &str, &str)] = &[
    (
        "cs",
        "Czech",
        "nplurals=3; plural=(n==1) ? 0 : (n>=2 && n<=4) ? 1 : 2;",
    ),
    ("da", "Danish", "nplurals=2; plural=(n != 1);"),
    ("de", "German", "nplurals=2; plural=(n != 1);"),
    ("el", "Greek", "nplurals=2; plural=(n != 1);"),
    ("es", "Spanish", "nplurals=2; plural=(n != 1);"),
    ("et", "Estonian", "nplurals=2; plural=(n != 1);"),
    ("fi", "Finnish", "nplurals=2; plural=(n != 1);"),
    ("fr", "French", "nplurals=2; plural=(n > 1);"),
    ("hu", "Hungarian", "nplurals=2; plural=(n != 1);"),
    ("it", "Italian", "nplurals=2; plural=(n != 1);"),
    (
        "lt",
        "Lithuanian",
        "nplurals=3; plural=(n%10==1 && n%100!=11 ? 0 : n%10>=2 && (n%100<10 || n%100>=20) ? 1 : 2);",
    ),
    (
        "lv",
        "Latvian",
        "nplurals=3; plural=(n%10==1 && n%100!=11 ? 0 : n != 0 ? 1 : 2);",
    ),
    ("nb", "Norwegian Bokmål", "nplurals=2; plural=(n != 1);"),
    (
        "pl",
        "Polish",
        "nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);",
    ),
    (
        "pt",
        "Portuguese (Portugal)",
        "nplurals=2; plural=(n != 1);",
    ),
    (
        "ro",
        "Romanian",
        "nplurals=3; plural=(n==1 ? 0 : (n==0 || (n%100 > 0 && n%100 < 20)) ? 1 : 2);",
    ),
    (
        "sk",
        "Slovak",
        "nplurals=3; plural=(n==1) ? 0 : (n>=2 && n<=4) ? 1 : 2;",
    ),
    ("sv", "Swedish", "nplurals=2; plural=(n != 1);"),
];

/// The header entry (the translation of the empty message) of a `.po` file
/// as text, and the first line of the file.
fn po_header(po: &str) -> (String, String) {
    let first = po.lines().next().unwrap_or_default().to_owned();
    let mut header = String::new();
    let mut in_header = false;
    for line in po.lines() {
        let line = line.trim();
        if line.starts_with("msgstr") && in_header {
            header.push_str(&unquote(line.split_once(' ').map_or("", |(_, rest)| rest)));
            continue;
        }
        if in_header && line.starts_with('"') {
            header.push_str(&unquote(line));
        } else if in_header && header.is_empty() && line.is_empty() {
            continue;
        } else if in_header {
            break;
        }
        if line == "msgid \"\"" && !in_header {
            in_header = true;
        }
    }
    (header, first)
}

fn header_field<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == name).then_some(value.trim())
    })
}

fn without_whitespace(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Mismatches between the header of `po/<code>.po` and what its language
/// requires (`Language`, `Plural-Forms`, `Language-Team`, first comment line).
fn header_problems(code: &str, po: &str) -> Vec<String> {
    let file = format!("po/{code}.po");
    let Some((_, name, plural)) = LANGUAGES.iter().find(|(c, _, _)| *c == code) else {
        return vec![format!(
            "{file}: language {code} has no entry in LANGUAGES (crates/xtask/src/i18n.rs); \
             add its English name and Plural-Forms rule"
        )];
    };
    let (header, first) = po_header(po);
    let mut problems = Vec::new();
    let mut mismatch = |what: &str, expected: &str, found: &str| {
        problems.push(format!(
            "{file}: {what}: expected {expected:?}, found {found:?}"
        ));
    };
    let language = header_field(&header, "Language").unwrap_or_default();
    if language != code {
        mismatch("header Language", code, language);
    }
    let found = header_field(&header, "Plural-Forms").unwrap_or_default();
    if without_whitespace(found) != without_whitespace(plural) {
        mismatch("header Plural-Forms", plural, found);
    }
    let team = header_field(&header, "Language-Team").unwrap_or_default();
    if team != *name {
        mismatch("header Language-Team", name, team);
    }
    if !first.starts_with(&format!("# {name} translation")) {
        mismatch(
            "first comment line",
            &format!("# {name} translation ..."),
            &first,
        );
    }
    problems
}

// ---- translation checks ----

/// Messages of a `.po` file whose translation uses `{placeholders}` the message
/// does not have (a placeholder that is missing is allowed: a plural form may
/// leave out the number).
fn placeholder_problems(po: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut ids = String::new();
    let mut strs: Vec<String> = Vec::new();
    let flush = |ids: &mut String, strs: &mut Vec<String>, problems: &mut Vec<String>| {
        let allowed = placeholders(ids);
        for translation in strs.iter() {
            for name in placeholders(translation) {
                if !allowed.contains(&name) {
                    problems.push(format!(
                        "the translation of {:?} uses {{{name}}}, which the message does not have",
                        ids.lines().next().unwrap_or_default()
                    ));
                }
            }
        }
        ids.clear();
        strs.clear();
    };
    let mut state = 0; // 0 other, 1 msgid/msgid_plural, 2 msgstr
    for line in po.lines() {
        let line = line.trim();
        let (keyword, rest) = line.split_once(' ').unwrap_or((line, ""));
        match keyword {
            "msgctxt" | "#" => {}
            "msgid" => {
                flush(&mut ids, &mut strs, &mut problems);
                state = 1;
                ids.push_str(&unquote(rest));
            }
            "msgid_plural" => {
                state = 1;
                ids.push('\n');
                ids.push_str(&unquote(rest));
            }
            k if k.starts_with("msgstr") => {
                state = 2;
                strs.push(unquote(rest));
            }
            _ if line.starts_with('"') => match state {
                1 => ids.push_str(&unquote(line)),
                2 => {
                    if let Some(last) = strs.last_mut() {
                        last.push_str(&unquote(line));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    flush(&mut ids, &mut strs, &mut problems);
    // The header entry (empty msgid) has no placeholders to check.
    problems
}

fn unquote(text: &str) -> String {
    let inner = text
        .trim()
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or("");
    inner
        .replace("\\n", "\n")
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

fn placeholders(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        match after.find('}') {
            Some(end)
                if end > 0
                    && after[..end]
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') =>
            {
                names.push(after[..end].to_owned());
                rest = &after[end + 1..];
            }
            _ => rest = after,
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_saying_directory_is_reported() {
        let pot = "msgid \"Open the directory\"\nmsgstr \"\"\n\n\
                   msgid \"\"\n\"Two \"\n\"Directories\"\nmsgstr \"\"\n\n\
                   msgid \"One folder\"\nmsgid_plural \"{n} directories\"\nmsgstr[0] \"\"\n\n\
                   msgctxt \"menu\"\nmsgid \"Directory\"\nmsgstr \"\"\n";
        assert_eq!(folder_wording_problems(pot).len(), 4);
    }

    #[test]
    fn the_exceptions_pass() {
        let pot = "msgid \"Cannot open {directory}\"\nmsgstr \"\"\n\n\
                   msgctxt \"command search terms\"\nmsgid \"home directory\"\nmsgstr \"\"\n\n\
                   msgid \"the VMDK grain directory is damaged\"\nmsgstr \"\"\n\n\
                   msgid \"file, directory, symlink or special\"\nmsgstr \"\"\n";
        assert_eq!(folder_wording_problems(pot), Vec::<String>::new());
    }

    const GOOD: &str = "# Polish translation of lcmd.\n#\nmsgid \"\"\nmsgstr \"\"\n\"Language-Team: Polish\\n\"\n\"Language: pl\\n\"\n\"Plural-Forms: nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);\\n\"\n\nmsgid \"A\"\nmsgstr \"B\"\n";

    #[test]
    fn a_good_header_passes() {
        assert_eq!(header_problems("pl", GOOD), Vec::<String>::new());
        let (header, _) = po_header(GOOD);
        assert_eq!(header_field(&header, "Language"), Some("pl"));
    }

    #[test]
    fn plural_forms_ignore_whitespace() {
        let spaced = GOOD.replace("nplurals=3; plural=", "nplurals = 3;plural =");
        assert_eq!(header_problems("pl", &spaced), Vec::<String>::new());
    }

    #[test]
    fn a_wrong_language_is_reported() {
        let bad = GOOD.replace("Language: pl", "Language: cs");
        let problems = header_problems("pl", &bad);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("Language") && problems[0].contains("\"cs\""));
    }

    #[test]
    fn a_wrong_plural_rule_is_reported() {
        let bad = GOOD.replace(
            "n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2",
            "(n==1) ? 0 : (n>=2 && n<=4) ? 1 : 2",
        );
        let problems = header_problems("pl", &bad);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("Plural-Forms"));
    }

    #[test]
    fn a_wrong_team_or_comment_is_reported() {
        let bad = GOOD
            .replace("Language-Team: Polish", "Language-Team: Czech")
            .replace("# Polish translation", "# Czech translation");
        assert_eq!(header_problems("pl", &bad).len(), 2);
    }

    #[test]
    fn a_language_missing_from_the_table_is_reported() {
        let problems = header_problems("xx", GOOD);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("no entry in LANGUAGES"));
    }

    #[test]
    fn shipped_catalogs_have_correct_headers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        if let Ok(codes) = read_linguas(&root) {
            for code in codes {
                let po = fs::read_to_string(root.join("po").join(format!("{code}.po"))).unwrap();
                assert_eq!(header_problems(&code, &po), Vec::<String>::new());
            }
        }
    }

    fn scan(source: &str) -> Catalog {
        let mut catalog = Catalog::new();
        scan_source(source, "a.rs", &mut catalog).unwrap();
        catalog
    }

    #[test]
    fn finds_calls_in_code_and_macros() {
        let catalog = scan(
            r#"
            fn f() {
                let a = gettext("Open");
                println!("{}", gettext("In a macro"));
                let b = pgettext("verb", "Copy");
                let c = ngettext("{n} file", "{n} files", n);
                let d = lcmd_core::n_!("Marked");
                let e = plural_len(n, "One", "{n} more");
                gettext(variable);
            }
            "#,
        );
        let keys = catalog
            .keys()
            .map(|(c, m)| (c.as_deref(), m.as_str()))
            .collect::<Vec<_>>();
        assert!(keys.contains(&(None, "Open")));
        assert!(keys.contains(&(None, "In a macro")));
        assert!(keys.contains(&(Some("verb"), "Copy")));
        assert!(keys.contains(&(None, "{n} file")));
        assert!(keys.contains(&(None, "Marked")));
        assert!(keys.contains(&(None, "One")));
        assert_eq!(keys.len(), 6);
        assert_eq!(
            catalog[&(None, "{n} file".to_owned())].plural.as_deref(),
            Some("{n} files")
        );
    }

    #[test]
    fn skips_tests_and_definitions() {
        let catalog = scan(
            r#"
            pub fn gettext(msgid: &str) -> String { msgid.to_owned() }
            #[cfg(test)]
            mod tests { fn t() { gettext("Only in tests"); } }
            #[test]
            fn other() { gettext("Also only in tests"); }
            fn real() { gettext("Real"); }
            "#,
        );
        assert_eq!(catalog.len(), 1);
    }

    #[test]
    fn translator_comments_come_from_the_lines_above() {
        let catalog = scan(
            "fn f() {\n    // Translators: the verb.\n    // Second line.\n    let a = pgettext(\"c\", \"Copy\");\n    // an ordinary comment\n    gettext(\"Plain\");\n}\n",
        );
        assert_eq!(
            catalog[&(Some("c".to_owned()), "Copy".to_owned())].comments,
            ["Translators: the verb. Second line."]
        );
        assert_eq!(catalog[&(None, "Plain".to_owned())].comments.len(), 0);
    }

    #[test]
    fn literals_are_unescaped() {
        assert_eq!(
            unescape_literal(r#""a\nb\t\"q\" \u{e9}""#).unwrap(),
            "a\nb\t\"q\" é"
        );
        assert_eq!(
            unescape_literal("\"one \\\n      two\"").unwrap(),
            "one two"
        );
        assert_eq!(
            unescape_literal(r##"r#"raw "x" \n"#"##).unwrap(),
            r#"raw "x" \n"#
        );
        assert_eq!(unescape_literal("42"), None);
    }

    #[test]
    fn placeholders_of_a_translation_must_exist_in_the_message() {
        let po = "msgid \"Copy {count} of {name}\"\nmsgstr \"Kopia {count} z {name}\"\n\n\
                  msgid \"{n} file\"\nmsgid_plural \"{n} files\"\nmsgstr[0] \"Jeden plik\"\nmsgstr[1] \"{n} pliki\"\n\n\
                  msgid \"Open {what}\"\nmsgstr \"Otwórz {thing}\"\n";
        let problems = placeholder_problems(po);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("{thing}"));
    }
}
