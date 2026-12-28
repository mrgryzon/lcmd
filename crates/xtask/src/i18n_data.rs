//! Translation of the desktop entry and the `AppStream` metainfo
//! (`cargo xtask i18n merge-data OUTDIR`).
//!
//! The source files in `data/` stay in English. [`messages`] lists their
//! translatable strings (for `po/lcmd.pot`); [`merge`] writes copies with the
//! translations of `po/<lang>.po` added, like `msgfmt --desktop` and
//! `msgfmt --xml` do (no gettext tools needed): `Name[pl]=…` keys in the
//! desktop entry and an `xml:lang="pl"` copy after every translated element of
//! the metainfo. Packages install the merged files.
//!
//! Only entries with a translation that is not fuzzy are used; an entry whose
//! translation is invalid (the markup of a metainfo paragraph does not match,
//! a `Keywords` list has no trailing `;`, …) is an error, so a broken catalog
//! never reaches a package.

use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

pub const DESKTOP_FILE: &str = "data/io.github.mrgryzon.lcmd.desktop";
pub const POLICY_FILE: &str = "data/io.github.mrgryzon.lcmd.policy";
pub const METAINFO_FILE: &str = "data/io.github.mrgryzon.lcmd.metainfo.xml";

/// Keys of a desktop entry group that are translated.
const DESKTOP_KEYS: &[&str] = &["Name", "GenericName", "Comment", "Keywords"];

/// How a message is used, which decides how a translation is checked.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    DesktopText,
    DesktopList,
    Markup,
}

/// A translatable string of a data file.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Message {
    pub msgid: String,
    pub kind: Kind,
    pub comment: String,
    pub file: &'static str,
}

// ---- desktop entry ----

struct DesktopLine<'a> {
    /// The whole line including its newline.
    text: &'a str,
    /// `(key, value)` of a translatable key in a `Desktop …` group.
    key: Option<(&'a str, &'a str)>,
}

fn desktop_lines(text: &str) -> Vec<DesktopLine<'_>> {
    let mut group_ok = false;
    // The application name is a brand: only the names of actions are translated.
    let mut main_group = false;
    text.split_inclusive('\n')
        .map(|line| {
            let trimmed = line.trim_end_matches(['\n', '\r']);
            if trimmed.starts_with('[') {
                group_ok = trimmed.starts_with("[Desktop ");
                main_group = trimmed == "[Desktop Entry]";
                return DesktopLine {
                    text: line,
                    key: None,
                };
            }
            let key = trimmed.split_once('=').filter(|(key, _)| {
                group_ok && DESKTOP_KEYS.contains(key) && !(main_group && *key == "Name")
            });
            DesktopLine { text: line, key }
        })
        .collect()
}

fn desktop_unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('s') => out.push(' '),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn desktop_escape(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn desktop_comment(key: &str) -> &'static str {
    match key {
        "Name" => {
            "Translators: the application name in menus and launchers; it is normally left as it is."
        }
        "GenericName" => {
            "Translators: the kind of application, shown next to its name in menus and launchers (desktop entry)."
        }
        "Comment" => {
            "Translators: the short description shown as a tooltip or below the name in launchers (desktop entry)."
        }
        _ => {
            "Translators: search keywords of the desktop entry, a list separated by semicolons. Keep the semicolon at the end of the list."
        }
    }
}

fn desktop_messages(text: &str) -> Vec<Message> {
    desktop_lines(text)
        .into_iter()
        .filter_map(|line| line.key)
        .map(|(key, value)| {
            let list = key == "Keywords";
            Message {
                msgid: if list {
                    value.to_owned()
                } else {
                    desktop_unescape(value)
                },
                kind: if list {
                    Kind::DesktopList
                } else {
                    Kind::DesktopText
                },
                comment: desktop_comment(key).to_owned(),
                file: DESKTOP_FILE,
            }
        })
        .collect()
}

fn merge_desktop(text: &str, catalogs: &Catalogs) -> String {
    let mut out = String::new();
    for line in desktop_lines(text) {
        out.push_str(line.text);
        let Some((key, value)) = line.key else {
            continue;
        };
        let list = key == "Keywords";
        let msgid = if list {
            value.to_owned()
        } else {
            desktop_unescape(value)
        };
        if !line.text.ends_with('\n') {
            out.push('\n');
        }
        for (lang, translations) in catalogs {
            if let Some(translated) = translations.get(&msgid)
                && translated != &msgid
            {
                let value = if list {
                    translated.clone()
                } else {
                    desktop_escape(translated)
                };
                let _ = writeln!(out, "{key}[{lang}]={value}");
            }
        }
    }
    out
}

// ---- metainfo ----

/// An element of the metainfo that is translated.
struct Translatable<'a> {
    name: &'a str,
    /// The attributes after the name, as written (with the leading space).
    attributes: &'a str,
    /// Raw XML between the tags.
    inner: &'a str,
    /// Start of the line's indentation before the open tag (or the tag).
    indent: &'a str,
    /// Offset after the close tag.
    end: usize,
}

struct Open<'a> {
    name: &'a str,
    attributes: &'a str,
    start: usize,
    end: usize,
}

/// Finds the end of a tag starting at `from` (after `<`), respecting quotes.
fn tag_end(text: &str, from: usize) -> Result<usize> {
    let mut quote = None;
    for (offset, c) in text[from..].char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return Ok(from + offset),
            _ => {}
        }
    }
    bail!("unterminated tag in the metainfo")
}

fn is_translatable(name: &str, ancestors: &[&str], attributes: &str) -> bool {
    if attributes.contains("translate=\"no\"")
        || attributes.contains("translate='no'")
        || attributes.contains("xml:lang")
    {
        return false;
    }
    let parent = ancestors.last().copied().unwrap_or("");
    match name {
        "summary" => parent == "component",
        "name" => parent == "component" || parent == "developer",
        "keyword" => parent == "keywords",
        "caption" => parent == "screenshot",
        "p" | "li" => ancestors.contains(&"description"),
        _ => false,
    }
}

fn translatable_elements(text: &str) -> Result<Vec<Translatable<'_>>> {
    let mut found = Vec::new();
    let mut stack: Vec<Open<'_>> = Vec::new();
    // Elements inside a translated one are markup of its text.
    let mut inside: Option<usize> = None;
    let mut at = 0;
    while let Some(offset) = text[at..].find('<') {
        let start = at + offset;
        let rest = &text[start..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").context("unterminated comment")?;
            at = start + end + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            bail!("CDATA sections are not supported in the metainfo");
        }
        let end = tag_end(text, start + 1)?;
        at = end + 1;
        let body = &text[start + 1..end];
        if body.starts_with('?') || body.starts_with('!') {
            continue;
        }
        if let Some(name) = body.strip_prefix('/') {
            let Some(open) = stack.pop() else {
                bail!("unexpected </{}> in the metainfo", name.trim());
            };
            if open.name != name.trim() {
                bail!("</{}> closes <{}>", name.trim(), open.name);
            }
            if inside == Some(stack.len()) {
                inside = None;
                let line_start = text[..open.start].rfind('\n').map_or(0, |i| i + 1);
                let before = &text[line_start..open.start];
                found.push(Translatable {
                    name: open.name,
                    attributes: open.attributes,
                    inner: &text[open.end + 1..start],
                    indent: if before.trim().is_empty() { before } else { "" },
                    end: at,
                });
            }
            continue;
        }
        let self_closing = body.ends_with('/');
        let body = body.trim_end_matches('/');
        let (name, attributes) =
            body.split_at(body.find(|c: char| c.is_whitespace()).unwrap_or(body.len()));
        if self_closing {
            continue;
        }
        let ancestors = stack.iter().map(|o| o.name).collect::<Vec<_>>();
        if inside.is_none() && is_translatable(name, &ancestors, attributes) {
            inside = Some(stack.len());
        }
        stack.push(Open {
            name,
            attributes,
            start,
            end,
        });
    }
    if !stack.is_empty() {
        bail!("the metainfo has unclosed elements");
    }
    Ok(found)
}

/// Collapses runs of white space like gettext's XML tools do.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn markup_comment(name: &str) -> &'static str {
    match name {
        "summary" => {
            "Translators: the one-line summary of the application in software centres (AppStream). No full stop at the end."
        }
        "name" => {
            "Translators: a name in the AppStream metadata (the application or its developers)."
        }
        "keyword" => {
            "Translators: a search keyword of the application in software centres (AppStream)."
        }
        "caption" => "Translators: the caption of a screenshot in software centres (AppStream).",
        _ => {
            "Translators: a paragraph or list item of the description in software centres (AppStream). Keep the markup tags such as <em> and <code> and translate the text between them."
        }
    }
}

fn metainfo_messages(text: &str) -> Result<Vec<Message>> {
    Ok(translatable_elements(text)?
        .into_iter()
        .filter_map(|element| {
            let msgid = collapse(element.inner);
            (!msgid.is_empty()).then(|| Message {
                msgid,
                kind: Kind::Markup,
                comment: markup_comment(element.name).to_owned(),
                file: METAINFO_FILE,
            })
        })
        .collect())
}

fn merge_metainfo(text: &str, catalogs: &Catalogs) -> Result<String> {
    let mut out = String::new();
    let mut copied = 0;
    let mut elements = translatable_elements(text)?;
    elements.sort_by_key(|element| element.end);
    for element in elements {
        out.push_str(&text[copied..element.end]);
        copied = element.end;
        let msgid = collapse(element.inner);
        for (lang, translations) in catalogs {
            if let Some(translated) = translations.get(&msgid)
                && translated != &msgid
            {
                let _ = write!(
                    out,
                    "\n{indent}<{name}{attributes} xml:lang=\"{lang}\">{translated}</{name}>",
                    indent = element.indent,
                    name = element.name,
                    attributes = element.attributes,
                );
            }
        }
    }
    out.push_str(&text[copied..]);
    Ok(out)
}

/// Tag names of inline markup, or an error when it is malformed.
fn markup_tags(text: &str) -> Result<Vec<String>, String> {
    let mut tags = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut at = 0;
    let bytes = text.as_bytes();
    while at < text.len() {
        match bytes[at] {
            b'<' => {
                let end = text[at..]
                    .find('>')
                    .ok_or_else(|| "a '<' without a closing '>'".to_owned())?;
                let body = &text[at + 1..at + end];
                if let Some(name) = body.strip_prefix('/') {
                    let name = name.trim();
                    if stack.pop().as_deref() != Some(name) {
                        return Err(format!("the tag </{name}> does not match"));
                    }
                    tags.push(format!("/{name}"));
                } else {
                    let self_closing = body.ends_with('/');
                    let name = body
                        .trim_end_matches('/')
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    if name.is_empty() {
                        return Err("an empty tag".to_owned());
                    }
                    if !self_closing {
                        stack.push(name.clone());
                    }
                    tags.push(name);
                }
                at += end + 1;
            }
            b'&' => {
                let end = text[at..]
                    .find(';')
                    .filter(|end| *end <= 10)
                    .ok_or_else(|| "a '&' that is not an entity (write &amp;)".to_owned())?;
                let entity = &text[at + 1..at + end];
                let numeric = entity.strip_prefix('#').is_some_and(|digits| {
                    let hex = digits.strip_prefix('x');
                    let (digits, radix) = hex.map_or((digits, 10), |h| (h, 16));
                    !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix))
                });
                if !numeric && !["amp", "lt", "gt", "quot", "apos"].contains(&entity) {
                    return Err(format!("the unknown entity &{entity};"));
                }
                at += end + 1;
            }
            _ => at += text[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    if let Some(open) = stack.last() {
        return Err(format!("the tag <{open}> is not closed"));
    }
    tags.sort();
    Ok(tags)
}

// ---- catalogs ----

/// `lang -> msgid -> msgstr` of the usable translations.
pub type Catalogs = BTreeMap<String, BTreeMap<String, String>>;

struct PoMessage {
    context: bool,
    plural: bool,
    fuzzy: bool,
    msgid: String,
    msgstr: String,
}

fn po_unquote(text: &str) -> String {
    let inner = text
        .trim()
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or("");
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The messages of a `.po` file (the header and obsolete entries are left out).
fn parse_po(text: &str) -> Vec<PoMessage> {
    #[derive(PartialEq)]
    enum Part {
        None,
        Id,
        Str,
        Other,
    }
    let mut messages = Vec::new();
    let mut current: Option<PoMessage> = None;
    let mut fuzzy = false;
    let mut part = Part::None;
    let mut flush = |current: &mut Option<PoMessage>| {
        if let Some(message) = current.take()
            && !message.msgid.is_empty()
        {
            messages.push(message);
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("#~") {
            continue;
        }
        if line.starts_with('#') || line.is_empty() {
            if part == Part::Str {
                flush(&mut current);
                part = Part::None;
            }
            if let Some(flags) = line.strip_prefix("#,") {
                fuzzy |= flags.split(',').any(|f| f.trim() == "fuzzy");
            }
            continue;
        }
        let (keyword, rest) = line.split_once(' ').unwrap_or((line, ""));
        match keyword {
            "msgctxt" => {
                if part == Part::Str {
                    flush(&mut current);
                }
                part = Part::Other;
                current = Some(PoMessage {
                    context: true,
                    plural: false,
                    fuzzy: std::mem::take(&mut fuzzy),
                    msgid: String::new(),
                    msgstr: String::new(),
                });
            }
            "msgid" => {
                if part == Part::Str {
                    flush(&mut current);
                }
                part = Part::Id;
                let message = current.get_or_insert_with(|| PoMessage {
                    context: false,
                    plural: false,
                    fuzzy: std::mem::take(&mut fuzzy),
                    msgid: String::new(),
                    msgstr: String::new(),
                });
                message.msgid = po_unquote(rest);
            }
            "msgid_plural" => {
                part = Part::Other;
                if let Some(message) = current.as_mut() {
                    message.plural = true;
                }
            }
            k if k.starts_with("msgstr") => {
                part = Part::Str;
                if let Some(message) = current.as_mut()
                    && k == "msgstr"
                {
                    message.msgstr = po_unquote(rest);
                }
            }
            _ if line.starts_with('"') => {
                let piece = po_unquote(line);
                if let Some(message) = current.as_mut() {
                    match part {
                        Part::Id => message.msgid.push_str(&piece),
                        Part::Str if !message.plural => message.msgstr.push_str(&piece),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    flush(&mut current);
    messages
}

/// Problems of a translation of `message` for its use, or `None`.
fn check_translation(msgid: &str, kinds: &BTreeSet<Kind>, msgstr: &str) -> Option<String> {
    for kind in kinds {
        let problem = match kind {
            Kind::DesktopText => None,
            Kind::DesktopList => {
                if msgstr.contains('\n') {
                    Some("contains a line break".to_owned())
                } else if !msgstr.ends_with(';') {
                    Some("a list of keywords must end with ';'".to_owned())
                } else {
                    None
                }
            }
            Kind::Markup => match (markup_tags(msgid), markup_tags(msgstr)) {
                (Ok(expected), Ok(found)) if expected == found => None,
                (Ok(_), Ok(_)) => Some("its markup tags differ from the message".to_owned()),
                (_, Err(error)) => Some(format!("invalid markup: {error}")),
                (Err(_), Ok(_)) => None,
            },
        };
        if let Some(problem) = problem {
            return Some(format!("the translation of {msgid:?}: {problem}"));
        }
    }
    None
}

/// The usable translations of `.po` files for `messages`: not fuzzy, not empty,
/// without context or plural forms. The errors name the invalid entries.
pub fn read_catalogs(
    messages: &[Message],
    po_files: &[(String, String)],
) -> Result<Catalogs, Vec<String>> {
    let mut kinds: BTreeMap<&str, BTreeSet<Kind>> = BTreeMap::new();
    for message in messages {
        kinds
            .entry(&message.msgid)
            .or_default()
            .insert(message.kind);
    }
    let mut catalogs = Catalogs::new();
    let mut problems = Vec::new();
    for (lang, text) in po_files {
        let mut translations = BTreeMap::new();
        for entry in parse_po(text) {
            if entry.fuzzy || entry.context || entry.plural || entry.msgstr.is_empty() {
                continue;
            }
            let Some(used) = kinds.get(entry.msgid.as_str()) else {
                continue;
            };
            if let Some(problem) = check_translation(&entry.msgid, used, &entry.msgstr) {
                problems.push(format!("po/{lang}.po: {problem}"));
                continue;
            }
            translations.insert(entry.msgid, entry.msgstr);
        }
        catalogs.insert(lang.clone(), translations);
    }
    if problems.is_empty() {
        Ok(catalogs)
    } else {
        Err(problems)
    }
}

/// The strings of the data files, in file order.
pub fn messages_of(desktop: &str, metainfo: &str) -> Result<Vec<Message>> {
    let mut messages = desktop_messages(desktop);
    messages.extend(metainfo_messages(metainfo)?);
    Ok(messages)
}

/// The data files with the translations added.
pub fn merged_text(desktop: &str, metainfo: &str, catalogs: &Catalogs) -> Result<(String, String)> {
    Ok((
        merge_desktop(desktop, catalogs),
        merge_metainfo(metainfo, catalogs)?,
    ))
}

// ---- files ----

fn languages(root: &Path) -> Result<Vec<String>> {
    let text = fs::read_to_string(root.join("po/LINGUAS")).context("reading po/LINGUAS")?;
    let mut codes = text
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .flat_map(str::split_whitespace)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    codes.sort();
    codes.dedup();
    Ok(codes)
}

struct Sources {
    desktop: String,
    metainfo: String,
    messages: Vec<Message>,
    po_files: Vec<(String, String)>,
}

fn load(root: &Path) -> Result<Sources> {
    let desktop = fs::read_to_string(root.join(DESKTOP_FILE)).context(DESKTOP_FILE)?;
    let metainfo = fs::read_to_string(root.join(METAINFO_FILE)).context(METAINFO_FILE)?;
    let messages = messages_of(&desktop, &metainfo)?;
    let mut po_files = Vec::new();
    for lang in languages(root)? {
        let path = root.join("po").join(format!("{lang}.po"));
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        po_files.push((lang, text));
    }
    Ok(Sources {
        desktop,
        metainfo,
        messages,
        po_files,
    })
}

/// The `<description>` and `<message>` texts of the polkit policy. polkit
/// translates them at run time from the installed `lcmd` catalog (the policy
/// names it in `gettext-domain`), so they only need to be in the template.
fn policy_messages(text: &str) -> Vec<Message> {
    let mut messages = Vec::new();
    for (tag, comment) in [
        (
            "description",
            "Translators: the title of the polkit dialog that asks for the password to start the administrator helper of lcmd (polkit policy).",
        ),
        (
            "message",
            "Translators: the sentence in the polkit dialog that asks for the password to let lcmd work with administrator rights (polkit policy).",
        ),
    ] {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        let mut rest = text;
        while let Some(start) = rest.find(&open) {
            let after = &rest[start + open.len()..];
            let Some(end) = after.find(&close) else { break };
            messages.push(Message {
                msgid: after[..end].trim().to_owned(),
                kind: Kind::DesktopText,
                comment: comment.to_owned(),
                file: POLICY_FILE,
            });
            rest = &after[end + close.len()..];
        }
    }
    messages
}

/// The messages of `data/` for `po/lcmd.pot`.
pub fn messages(root: &Path) -> Result<Vec<Message>> {
    let desktop = fs::read_to_string(root.join(DESKTOP_FILE)).context(DESKTOP_FILE)?;
    let metainfo = fs::read_to_string(root.join(METAINFO_FILE)).context(METAINFO_FILE)?;
    let policy = fs::read_to_string(root.join(POLICY_FILE)).context(POLICY_FILE)?;
    let mut messages = messages_of(&desktop, &metainfo)?;
    messages.extend(policy_messages(&policy));
    Ok(messages)
}

/// Problems of the translations of the data files in `po/*.po`.
pub fn check(root: &Path) -> Result<Vec<String>> {
    let sources = load(root)?;
    Ok(read_catalogs(&sources.messages, &sources.po_files)
        .err()
        .unwrap_or_default())
}

/// `cargo xtask i18n merge-data OUTDIR`: writes the translated desktop entry
/// and metainfo (same file names as in `data/`) into `out`.
pub fn merge(root: &Path, out: &Path) -> Result<()> {
    let sources = load(root)?;
    let catalogs = read_catalogs(&sources.messages, &sources.po_files).map_err(|problems| {
        anyhow::anyhow!("invalid translations:\n  {}", problems.join("\n  "))
    })?;
    let (desktop, metainfo) = merged_text(&sources.desktop, &sources.metainfo, &catalogs)?;
    fs::create_dir_all(out)?;
    for (source, text) in [(DESKTOP_FILE, desktop), (METAINFO_FILE, metainfo)] {
        let name = Path::new(source)
            .file_name()
            .context("file name of a data file")?;
        fs::write(out.join(name), text)?;
    }
    let used = catalogs.values().filter(|c| !c.is_empty()).count();
    println!(
        "merged the translations of {used} language(s) into {}",
        out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESKTOP: &str = "[Desktop Entry]\nName=lcmd\nGenericName=File manager\nComment=Say \"hi\"\\nthere\nIcon=x\nKeywords=file;dir;\n\n[Desktop Action new]\nName=New window\n";
    const METAINFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<component type="desktop-application">
  <name translate="no">lcmd</name>
  <summary>Dual-pane file manager</summary>
  <description>
    <p>
      Use <em>two</em> panels and
      <code>F5</code> to copy &amp; move.
    </p>
    <ul>
      <li>Tabs</li>
    </ul>
  </description>
  <developer id="x">
    <name translate="no">Nobody</name>
  </developer>
  <keywords>
    <keyword>commander</keyword>
  </keywords>
  <screenshots>
    <screenshot>
      <caption>Full view</caption>
    </screenshot>
  </screenshots>
  <releases>
    <release version="1">
      <description>
        <p>First release.</p>
      </description>
    </release>
  </releases>
</component>
"#;

    fn po(entries: &[(&str, &str)]) -> String {
        let mut text = String::from("msgid \"\"\nmsgstr \"\"\n\"Language: pl\\n\"\n\n");
        for (id, str) in entries {
            let _ = write!(text, "msgid {id:?}\nmsgstr {str:?}\n\n");
        }
        text
    }

    fn catalogs(entries: &[(&str, &str)]) -> Result<Catalogs, Vec<String>> {
        let messages = messages_of(DESKTOP, METAINFO).unwrap();
        read_catalogs(&messages, &[("pl".to_owned(), po(entries))])
    }

    #[test]
    fn extracts_the_polkit_policy_strings() {
        let policy = include_str!("../../../data/io.github.mrgryzon.lcmd.policy");
        let ids: Vec<_> = policy_messages(policy)
            .into_iter()
            .map(|m| m.msgid)
            .collect();
        assert_eq!(
            ids,
            [
                "Run the lcmd file helper as administrator",
                "Authentication is required to let lcmd work with administrator rights"
            ]
        );
    }

    #[test]
    fn extracts_desktop_and_metainfo_strings() {
        let messages = messages_of(DESKTOP, METAINFO).unwrap();
        let ids = messages
            .iter()
            .map(|m| (m.msgid.as_str(), m.kind))
            .collect::<Vec<_>>();
        assert!(!ids.iter().any(|(id, _)| *id == "lcmd"));
        assert!(ids.contains(&("Say \"hi\"\nthere", Kind::DesktopText)));
        assert!(ids.contains(&("file;dir;", Kind::DesktopList)));
        assert!(ids.contains(&("New window", Kind::DesktopText)));
        assert!(ids.contains(&("Dual-pane file manager", Kind::Markup)));
        assert!(ids.contains(&(
            "Use <em>two</em> panels and <code>F5</code> to copy &amp; move.",
            Kind::Markup
        )));
        assert!(ids.contains(&("Tabs", Kind::Markup)));
        assert!(ids.contains(&("commander", Kind::Markup)));
        assert!(ids.contains(&("Full view", Kind::Markup)));
        assert!(ids.contains(&("First release.", Kind::Markup)));
        // `translate="no"` and `Icon` are left out.
        assert!(!ids.iter().any(|(id, _)| *id == "Nobody" || *id == "x"));
        assert!(
            messages
                .iter()
                .all(|m| m.comment.starts_with("Translators:"))
        );
    }

    #[test]
    fn merges_desktop_keys_with_escaping() {
        let catalogs = catalogs(&[
            ("File manager", "Menedżer plików"),
            ("Say \"hi\"\nthere", "Powiedz\ntam\\"),
            ("file;dir;", "plik;katalog;"),
        ])
        .unwrap();
        let (desktop, _) = merged_text(DESKTOP, METAINFO, &catalogs).unwrap();
        assert!(desktop.contains("GenericName=File manager\nGenericName[pl]=Menedżer plików\n"));
        assert!(desktop.contains("Comment[pl]=Powiedz\\ntam\\\\\n"));
        assert!(desktop.contains("Keywords=file;dir;\nKeywords[pl]=plik;katalog;\n"));
        // Same as the original: nothing to add; untranslated: left out.
        assert!(!desktop.contains("\nName[pl]"));
        assert!(desktop.contains("Icon=x\n"));
    }

    #[test]
    fn merges_metainfo_elements_with_nested_markup() {
        let catalogs = catalogs(&[
            (
                "Use <em>two</em> panels and <code>F5</code> to copy &amp; move.",
                "Użyj <em>dwóch</em> paneli i <code>F5</code>, aby kopiować &amp; przenosić.",
            ),
            ("Dual-pane file manager", "Menedżer plików"),
            ("Full view", "Pełny widok"),
            ("commander", ""),
            ("Tabs", "Karty"),
        ])
        .unwrap();
        let (_, metainfo) = merged_text(DESKTOP, METAINFO, &catalogs).unwrap();
        assert!(metainfo.contains(
            "    </p>\n    <p xml:lang=\"pl\">Użyj <em>dwóch</em> paneli i <code>F5</code>, aby kopiować &amp; przenosić.</p>\n    <ul>"
        ));
        assert!(metainfo.contains(
            "<summary>Dual-pane file manager</summary>\n  <summary xml:lang=\"pl\">Menedżer plików</summary>"
        ));
        assert!(metainfo.contains("<li xml:lang=\"pl\">Karty</li>"));
        assert!(metainfo.contains("<caption xml:lang=\"pl\">Pełny widok</caption>"));
        // Empty translation: left out; translate="no": left alone.
        assert!(!metainfo.contains("<keyword xml:lang"));
        assert!(!metainfo.contains("Nobody</name>\n    <name"));
        // The result is still the original document plus the added elements.
        assert_eq!(metainfo.matches("xml:lang").count(), 4);
        assert!(translatable_elements(&metainfo).unwrap().len() >= 6);
    }

    #[test]
    fn fuzzy_context_and_unknown_entries_are_ignored() {
        let text = "msgid \"\"\nmsgstr \"\"\n\n#, fuzzy\nmsgid \"Tabs\"\nmsgstr \"Zakładki\"\n\n#, c-format, fuzzy\nmsgid \"Full view\"\nmsgstr \"Pełny\"\n\nmsgctxt \"x\"\nmsgid \"commander\"\nmsgstr \"komandor\"\n\nmsgid \"Not in the data\"\nmsgstr \"Nie\"\n\n#~ msgid \"New window\"\n#~ msgstr \"Nowe okno\"\n\nmsgid \"File manager\"\nmsgstr \"Menedżer\"\n";
        let messages = messages_of(DESKTOP, METAINFO).unwrap();
        let catalogs = read_catalogs(&messages, &[("pl".to_owned(), text.to_owned())]).unwrap();
        let keys = catalogs["pl"].keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys, ["File manager"]);
    }

    #[test]
    fn multiline_po_strings_are_joined() {
        let text = "msgid \"\"\nmsgstr \"\"\n\nmsgid \"\"\n\"Full \"\n\"view\"\nmsgstr \"\"\n\"Pełny \"\n\"widok\"\n";
        let messages = messages_of(DESKTOP, METAINFO).unwrap();
        let catalogs = read_catalogs(&messages, &[("pl".to_owned(), text.to_owned())]).unwrap();
        assert_eq!(catalogs["pl"]["Full view"], "Pełny widok");
    }

    #[test]
    fn invalid_translations_are_rejected() {
        for (id, bad) in [
            ("file;dir;", "plik;katalog"),
            ("Tabs", "<b>Karty</b>"),
            (
                "Use <em>two</em> panels and <code>F5</code> to copy &amp; move.",
                "Użyj <em>dwóch</em> paneli i <code>F5</code> & więcej",
            ),
            (
                "Use <em>two</em> panels and <code>F5</code> to copy &amp; move.",
                "Użyj <em>dwóch paneli i <code>F5</code> aby.",
            ),
            ("Tabs", "Karty <"),
        ] {
            let error = catalogs(&[(id, bad)]).unwrap_err();
            assert_eq!(error.len(), 1, "{bad}");
            assert!(error[0].starts_with("po/pl.po:"), "{error:?}");
        }
    }

    #[test]
    fn the_repository_files_extract_and_merge() {
        let desktop = include_str!("../../../data/io.github.mrgryzon.lcmd.desktop");
        let metainfo = include_str!("../../../data/io.github.mrgryzon.lcmd.metainfo.xml");
        let messages = messages_of(desktop, metainfo).unwrap();
        assert!(messages.iter().any(|m| m.msgid == "Dual-pane file manager"));
        assert!(
            messages
                .iter()
                .any(|m| m.kind == Kind::DesktopList && m.msgid.ends_with(';'))
        );
        let (merged, _) = merged_text(desktop, metainfo, &Catalogs::new()).unwrap();
        assert_eq!(merged, desktop);
    }
}
