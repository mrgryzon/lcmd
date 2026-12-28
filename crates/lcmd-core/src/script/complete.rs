//! Code completion for Rhai expressions and scripts.
//!
//! [`completions`] answers "what can be typed at this cursor position": the
//! variables of the [`Context`], the app's functions, Rhai keywords and the names
//! the source defines itself, or, after a `.`, the methods of the left-hand value
//! when its type is known. The data comes from the [`registry`].
//!
//! Where a variable holds a file (`entry[…]`), the properties of the file are
//! proposed as well, from the property descriptors: the standard catalogue and
//! those the file system declares. An [`EntrySample`] adds the values of one
//! file. Every value comes from the listing: completing reads no file.

use crate::i18n::gettext;
use std::ops::Range;

use crate::Entry;
use crate::property::{self, PropertyDescriptor, PropertyType};

use super::api;
use super::highlight::{Token, TokenKind, highlight};
use super::registry::{self, Context, ValueType};
use super::template::find_closing;
use super::time::TimeFormatter;

/// What a template or script can be completed against: the file system and, for
/// the values, one of its files. The default knows only the standard properties.
#[derive(Clone, Copy, Default)]
pub struct EntrySample<'a> {
    /// The properties the file system declares
    /// ([`FsInfo::properties`](crate::FsInfo)); the standard ones need not be
    /// repeated.
    pub declared: &'a [PropertyDescriptor],
    /// The file whose values are shown.
    pub entry: Option<&'a Entry>,
    /// Formats times as the columns do (UTC when absent).
    pub formatter: Option<&'a dyn TimeFormatter>,
}

impl EntrySample<'_> {
    /// The standard properties, then those only the file system declares.
    fn properties(&self) -> impl Iterator<Item = &PropertyDescriptor> {
        property::standard().iter().chain(
            self.declared
                .iter()
                .filter(|descriptor| !property::is_standard(&descriptor.key)),
        )
    }

    /// The value of the property `key` as a template shows it, and whether the
    /// file has none. Without a file, neither.
    fn value(&self, key: &str) -> (Option<String>, bool) {
        let Some(entry) = self.entry else {
            return (None, false);
        };
        let value = match key {
            "is_dir" => Some(entry.is_dir_like().to_string()),
            "is_link" => Some(entry.is_link().to_string()),
            key => entry.property(key).map(|value| {
                api::display(
                    &api::property_dynamic(Some(value)),
                    self.formatter.unwrap_or(&super::time::Utc),
                )
            }),
        };
        let missing = value.is_none();
        (value, missing)
    }
}

/// What a completion item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    /// A variable of the context or one the source defines.
    Variable,
    /// A property of the entry (`name`, `size`, `modified`, ...).
    Property,
    Function,
    Keyword,
    /// A method after a `.`.
    Method,
}

/// One proposal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// What the list shows.
    pub label: String,
    /// What replaces the word under the cursor.
    pub insert: String,
    pub kind: ItemKind,
    /// The type or the signature.
    pub detail: String,
    /// One line of explanation (may be empty).
    pub doc: String,
    /// The value of the sample file, as a template shows it.
    pub value: Option<String>,
    /// There is a sample file and it has no such value.
    pub missing: bool,
}

/// The proposals for a cursor position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completions {
    /// The byte range an inserted item replaces: the whole word under the cursor.
    pub replace: Range<usize>,
    pub items: Vec<Item>,
}

impl Completions {
    fn none(at: usize) -> Self {
        Self {
            replace: at..at,
            items: Vec::new(),
        }
    }
}

fn is_word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// Proposals for `src` with the cursor at byte offset `cursor` (clamped to the text
/// and moved back to a character boundary).
pub fn completions(src: &str, cursor: usize, context: Context) -> Completions {
    completions_with(src, cursor, context, &EntrySample::default())
}

/// [`completions`] with the properties and values of `sample`.
pub fn completions_with(
    src: &str,
    cursor: usize,
    context: Context,
    sample: &EntrySample,
) -> Completions {
    let mut cursor = cursor.min(src.len());
    while !src.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let tokens = highlight(src);
    if let Some(completions) = property_keys(src, &tokens, cursor, context, sample) {
        return completions;
    }
    if inside_text(src, &tokens, cursor) {
        return Completions::none(cursor);
    }
    let start = src[..cursor]
        .char_indices()
        .rev()
        .take_while(|(_, ch)| is_word_char(*ch))
        .last()
        .map_or(cursor, |(index, _)| index);
    let end = cursor
        + src[cursor..]
            .char_indices()
            .find(|(_, ch)| !is_word_char(*ch))
            .map_or(src.len() - cursor, |(index, _)| index);
    if src[start..end].starts_with(|ch: char| ch.is_ascii_digit()) {
        return Completions::none(cursor);
    }
    let prefix = &src[start..cursor];
    let followed_by_call = src[end..].starts_with('(');

    let candidates = match member_receiver(src, &tokens, start, context) {
        Receiver::NotMember => globals(src, &tokens, (start, end), context, sample),
        Receiver::Known(ty) => methods(Some(ty), context),
        Receiver::Unknown => methods(None, context),
        Receiver::Range => return Completions::none(cursor),
    };
    let mut items = matching(candidates, prefix);
    if followed_by_call {
        for item in &mut items {
            if let Some(name) = item.insert.strip_suffix('(') {
                item.insert = name.to_owned();
            }
        }
    }
    Completions {
        replace: start..end,
        items,
    }
}

fn is_key_char(ch: char) -> bool {
    is_word_char(ch) || matches!(ch, '.' | '-' | ':')
}

/// The type of a property, as a script sees its values.
fn script_type(ty: PropertyType) -> &'static str {
    match ty {
        PropertyType::Bool => "bool",
        PropertyType::Time => "Time",
        PropertyType::Text => "string",
        _ => "int",
    }
}

fn property_item(
    label: String,
    insert: String,
    descriptor: &PropertyDescriptor,
    sample: &EntrySample,
) -> Item {
    let (value, missing) = sample.value(&descriptor.key);
    let text = if descriptor.description.is_empty() {
        &descriptor.label
    } else {
        &descriptor.description
    };
    Item {
        label,
        insert,
        kind: ItemKind::Property,
        detail: script_type(descriptor.ty).to_owned(),
        doc: gettext(text),
        value,
        missing,
    }
}

/// The property keys for a cursor inside the quotes of `entry["…"]` (or of any
/// other variable that holds a file); `None` anywhere else.
fn property_keys(
    src: &str,
    tokens: &[Token],
    cursor: usize,
    context: Context,
    sample: &EntrySample,
) -> Option<Completions> {
    let start = src[..cursor]
        .char_indices()
        .rev()
        .take_while(|(_, ch)| is_key_char(*ch))
        .last()
        .map_or(cursor, |(index, _)| index);
    let quote = start.checked_sub(1)?;
    if !src[quote..].starts_with('"')
        || !tokens.iter().any(|token| {
            token.range.start == quote && matches!(token.kind, TokenKind::String | TokenKind::Error)
        })
    {
        return None;
    }
    let before = src[..quote].trim_end().strip_suffix('[')?.trim_end();
    let owner = before
        .rsplit(|ch: char| !is_word_char(ch))
        .next()
        .unwrap_or_default();
    if registry::variable(context, owner)?.ty != ValueType::Entry {
        return None;
    }
    let end = cursor
        + src[cursor..]
            .find(|ch: char| !is_key_char(ch))
            .unwrap_or(src.len() - cursor);
    let closed = src[end..].starts_with('"');
    let mut items: Vec<Item> = sample
        .properties()
        .map(|descriptor| {
            let key = descriptor.key.as_str();
            let insert = if closed {
                key.to_owned()
            } else {
                format!("{key}\"]")
            };
            property_item(key.to_owned(), insert, descriptor, sample)
        })
        .collect();
    items.sort_by_key(|item| item.missing);
    Some(Completions {
        replace: start..end,
        items: matching(items, &src[start..cursor]),
    })
}

/// Whether the cursor is inside a string, a character or a comment, where nothing is
/// completed.
fn inside_text(src: &str, tokens: &[Token], cursor: usize) -> bool {
    tokens.iter().any(|token| {
        let Token { range, kind } = token;
        match kind {
            TokenKind::String => range.start < cursor && cursor < range.end,
            TokenKind::Error => range.start < cursor && cursor <= range.end,
            TokenKind::Comment => {
                let closed = src[range.clone()].starts_with("/*");
                range.start < cursor && (cursor < range.end || (!closed && cursor == range.end))
            }
            _ => false,
        }
    })
}

enum Receiver {
    /// The word is not after a `.`.
    NotMember,
    Known(ValueType),
    Unknown,
    /// After `..` (a range operator).
    Range,
}

/// What stands left of the `.` before the word that starts at `word_start`.
fn member_receiver(src: &str, tokens: &[Token], word_start: usize, context: Context) -> Receiver {
    let before = src[..word_start].trim_end();
    let Some(before_dot) = before.strip_suffix('.') else {
        return Receiver::NotMember;
    };
    if before_dot.ends_with('.') {
        return Receiver::Range;
    }
    let lhs_end = before_dot.trim_end().len();
    let Some((index, token)) = tokens
        .iter()
        .enumerate()
        .find(|(_, token)| token.range.end == lhs_end)
    else {
        return Receiver::Unknown;
    };
    let text = &src[token.range.clone()];
    match token.kind {
        TokenKind::String if !text.starts_with('\'') => Receiver::Known(ValueType::Text),
        TokenKind::Number if text.chars().all(|ch| ch.is_ascii_digit() || ch == '_') => {
            Receiver::Known(ValueType::Int)
        }
        TokenKind::Keyword if text == "true" || text == "false" => Receiver::Known(ValueType::Bool),
        TokenKind::AppObject | TokenKind::AppProperty | TokenKind::Identifier => {
            let chained = index > 0 && src[..token.range.start].trim_end().ends_with('.');
            match registry::variable(context, text) {
                Some(variable) if !chained => Receiver::Known(variable.ty),
                _ => Receiver::Unknown,
            }
        }
        _ => Receiver::Unknown,
    }
}

fn methods(owner: Option<ValueType>, context: Context) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    for method in registry::METHODS {
        if owner.is_some_and(|owner| owner != method.owner)
            || !method.in_context(context)
            || items.iter().any(|item| item.label == method.name)
        {
            continue;
        }
        items.push(Item {
            label: method.name.to_owned(),
            insert: if method.getter {
                method.name.to_owned()
            } else {
                format!("{}(", method.name)
            },
            kind: ItemKind::Method,
            detail: method.signature.to_owned(),
            doc: gettext(method.doc),
            value: None,
            missing: false,
        });
    }
    items
}

/// Variables, locals, functions and keywords; `word` is the range of the word being
/// typed, which does not count as a local definition.
fn globals(
    src: &str,
    tokens: &[Token],
    word: (usize, usize),
    context: Context,
    sample: &EntrySample,
) -> Vec<Item> {
    let mut items: Vec<Item> = registry::VARIABLES
        .iter()
        .filter(|variable| variable.contexts.contains(&context))
        .map(|variable| {
            // In a rename script `name` is the new name so far, not the file's.
            let known = variable.entry
                && variable.ty != ValueType::Entry
                && !(context == Context::RenameScript && variable.name == "name");
            let (value, missing) = if known {
                sample.value(variable.name)
            } else {
                (None, false)
            };
            Item {
                label: variable.name.to_owned(),
                insert: variable.name.to_owned(),
                kind: if variable.entry {
                    ItemKind::Property
                } else {
                    ItemKind::Variable
                },
                detail: variable.detail.to_owned(),
                doc: gettext(variable.doc),
                value,
                missing,
            }
        })
        .collect();
    // The other properties of the file, those it has first.
    if registry::variable(context, "entry").is_some() {
        let mut properties: Vec<Item> = sample
            .properties()
            .filter(|descriptor| registry::variable(context, &descriptor.key).is_none())
            .map(|descriptor| {
                let text = format!("entry[\"{}\"]", descriptor.key);
                property_item(text.clone(), text, descriptor, sample)
            })
            .collect();
        properties.sort_by_key(|item| item.missing);
        items.extend(properties);
    }
    for local in locals(src, tokens, word) {
        if !items.iter().any(|item| item.label == local) {
            items.push(Item {
                insert: local.clone(),
                label: local,
                kind: ItemKind::Variable,
                // Translators: shown in code completion for a variable the user defined in the script.
                detail: gettext("local"),
                doc: String::new(),
                value: None,
                missing: false,
            });
        }
    }
    let user: &[registry::Function] = if context == Context::UserCommand {
        registry::USER_FUNCTIONS
    } else {
        &[]
    };
    items.extend(registry::FUNCTIONS.iter().chain(user).map(|function| Item {
        label: function.name.to_owned(),
        insert: format!("{}(", function.name),
        kind: ItemKind::Function,
        detail: function.signature.to_owned(),
        doc: gettext(function.doc),
        value: None,
        missing: false,
    }));
    items.extend(registry::KEYWORDS.iter().map(|keyword| Item {
        label: (*keyword).to_owned(),
        insert: (*keyword).to_owned(),
        kind: ItemKind::Keyword,
        // Translators: shown in code completion for a language keyword such as "let".
        detail: gettext("keyword"),
        doc: String::new(),
        value: None,
        missing: false,
    }));
    items
}

/// Names the source declares with `let`, `const`, `fn` or `for`.
fn locals(src: &str, tokens: &[Token], word: (usize, usize)) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for pair in tokens.windows(2) {
        let [keyword, name] = pair else { continue };
        let is_declaration = keyword.kind == TokenKind::Keyword
            && matches!(&src[keyword.range.clone()], "let" | "const" | "fn" | "for");
        let declared = matches!(name.kind, TokenKind::Identifier | TokenKind::Function);
        if is_declaration && declared && (name.range.start, name.range.end) != word {
            let text = src[name.range.clone()].to_owned();
            if !names.contains(&text) {
                names.push(text);
            }
        }
    }
    names
}

/// The candidates that start with `prefix` (ignoring case), then those that contain
/// it; each group keeps the candidates' order.
fn matching(candidates: Vec<Item>, prefix: &str) -> Vec<Item> {
    if prefix.is_empty() {
        return candidates;
    }
    let prefix = prefix.to_lowercase();
    let (starts, rest): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|item| item.label.to_lowercase().starts_with(&prefix));
    let mut items = starts;
    items.extend(
        rest.into_iter()
            .filter(|item| item.label.to_lowercase().contains(&prefix)),
    );
    items
}

/// Byte ranges of the Rhai expressions of a rename mask: the code between `[=` and the
/// matching `]` (or the end of an unclosed one). `[[]` is a literal bracket.
pub fn mask_expressions(mask: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut index = 0;
    while let Some(offset) = mask[index..].find('[') {
        let open = index + offset;
        let rest = &mask[open + 1..];
        if rest.starts_with("[]") {
            index = open + 3;
        } else if rest.starts_with('=') {
            let code = open + 2;
            let end = find_closing(&mask[code..], '[', ']').map_or(mask.len(), |len| code + len);
            ranges.push(code..end);
            index = (end + 1).min(mask.len());
        } else {
            index = open + 1;
        }
    }
    ranges
}

/// [`highlight`] for the expressions of a rename mask; the rest of the mask is not
/// highlighted. Ranges are offsets into `mask`.
pub fn highlight_mask(mask: &str) -> Vec<Token> {
    highlight_ranges(mask, mask_expressions(mask))
}

/// [`completions`] for a rename mask: only inside a `[=…]` expression (a cursor
/// right after the closing `]` is outside).
pub fn mask_completions(mask: &str, cursor: usize, context: Context) -> Completions {
    mask_completions_with(mask, cursor, context, &EntrySample::default())
}

/// [`mask_completions`] with the properties and values of `sample`.
pub fn mask_completions_with(
    mask: &str,
    cursor: usize,
    context: Context,
    sample: &EntrySample,
) -> Completions {
    completions_in(mask, cursor, mask_expressions(mask), context, sample)
}

/// Byte ranges of the Rhai expressions of a template: the code between `{` and
/// the matching `}` (or the end of an unclosed one). `{{` is a literal brace.
pub fn template_expressions(template: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut index = 0;
    while let Some(offset) = template[index..].find('{') {
        let open = index + offset;
        if template[open + 1..].starts_with('{') {
            index = open + 2;
            continue;
        }
        let code = open + 1;
        let end =
            find_closing(&template[code..], '{', '}').map_or(template.len(), |len| code + len);
        ranges.push(code..end);
        index = (end + 1).min(template.len());
    }
    ranges
}

/// [`highlight`] for the expressions of a template; its text is not highlighted.
/// Ranges are offsets into `template`.
pub fn highlight_template(template: &str) -> Vec<Token> {
    highlight_ranges(template, template_expressions(template))
}

/// [`completions_with`] for a template: only inside a `{…}` placeholder.
pub fn template_completions(template: &str, cursor: usize, sample: &EntrySample) -> Completions {
    completions_in(
        template,
        cursor,
        template_expressions(template),
        Context::Entry,
        sample,
    )
}

fn highlight_ranges(text: &str, ranges: Vec<Range<usize>>) -> Vec<Token> {
    ranges
        .into_iter()
        .flat_map(|range| {
            let base = range.start;
            highlight(&text[range]).into_iter().map(move |token| Token {
                range: token.range.start + base..token.range.end + base,
                kind: token.kind,
            })
        })
        .collect()
}

fn completions_in(
    text: &str,
    cursor: usize,
    ranges: Vec<Range<usize>>,
    context: Context,
    sample: &EntrySample,
) -> Completions {
    let cursor = cursor.min(text.len());
    for range in ranges {
        if range.start <= cursor && cursor <= range.end {
            let base = range.start;
            let mut result = completions_with(&text[range], cursor - base, context, sample);
            result.replace = result.replace.start + base..result.replace.end + base;
            return result;
        }
    }
    Completions::none(cursor)
}

#[cfg(test)]
#[allow(clippy::assert_is_empty)]
mod tests {
    use super::*;

    fn labels(result: &Completions) -> Vec<&str> {
        result
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect()
    }

    fn nothing(result: &Completions) -> bool {
        result.items.is_empty()
    }

    fn at_end(src: &str, context: Context) -> Completions {
        completions(src, src.len(), context)
    }

    #[test]
    fn empty_source_offers_the_globals() {
        let result = at_end("", Context::Entry);
        assert_eq!(result.replace, 0..0);
        let labels = labels(&result);
        assert_eq!(labels[0], "name");
        for expected in ["size", "entry", "fmt_size", "let", "if"] {
            assert!(labels.contains(&expected), "{expected}");
        }
        assert!(
            !labels.contains(&"index"),
            "not a variable of the entry API"
        );
    }

    #[test]
    fn user_command_scripts_offer_their_functions_and_entry_properties() {
        let user = at_end("navi", Context::UserCommand);
        assert_eq!(labels(&user)[0], "navigate");
        assert_eq!(user.items[0].insert, "navigate(");
        assert!(labels(&at_end("other_", Context::UserCommand)).contains(&"other_folder"));
        for context in [Context::Entry, Context::Mask, Context::RenameScript] {
            assert!(!labels(&at_end("navi", context)).contains(&"navigate"));
            assert!(!labels(&at_end("cur", context)).contains(&"cursor"));
        }
        // Entry properties after a dot, inserted without parentheses.
        let members = at_end("cursor.si", Context::UserCommand);
        assert_eq!(labels(&members), ["size"]);
        assert_eq!(members.items[0].insert, "size");
        assert!(labels(&at_end("files.fil", Context::UserCommand)).contains(&"filter"));
        // Not in the other contexts, where entries have no properties.
        assert!(nothing(&at_end("entry.", Context::Entry)));
        assert!(!labels(&at_end("x.pat", Context::Entry)).contains(&"path"));
        // The entry variables are not variables of user command scripts.
        assert!(!labels(&at_end("siz", Context::UserCommand)).contains(&"size"));
    }

    #[test]
    fn contexts_decide_the_variables() {
        assert!(labels(&at_end("ori", Context::RenameScript)).contains(&"original"));
        assert!(labels(&at_end("coun", Context::Mask)).contains(&"counter"));
        assert!(!labels(&at_end("coun", Context::Mask)).contains(&"count"));
        assert!(labels(&at_end("coun", Context::RenameScript)).contains(&"count"));
        assert!(!labels(&at_end("ori", Context::Entry)).contains(&"original"));
    }

    #[test]
    fn prefix_matches_come_before_substring_matches() {
        let result = at_end("na", Context::RenameScript);
        assert_eq!(result.replace, 0..2);
        assert_eq!(result.items[0].label, "name");
        assert_eq!(result.items[0].kind, ItemKind::Property);

        let result = at_end("SIZE", Context::Entry);
        let labels = labels(&result);
        assert_eq!(labels[0], "size");
        assert_eq!(labels[1], "fmt_size", "substring after prefix");
        assert!(labels.contains(&"fmt_size_si"));
    }

    #[test]
    fn a_cursor_inside_a_word_replaces_the_whole_word() {
        let src = "x = nam + 1";
        let result = completions(src, 7, Context::Entry);
        assert_eq!(result.replace, 4..7);
        let src = "x = name + 1";
        let result = completions(src, 6, Context::Entry);
        assert_eq!(result.replace, 4..8);
        assert_eq!(
            result.items[0].label, "name",
            "prefix is the text before the cursor"
        );
    }

    #[test]
    fn functions_insert_a_parenthesis_unless_one_follows() {
        let result = at_end("fmt_s", Context::Entry);
        assert_eq!(result.items[0].insert, "fmt_size(");
        let result = completions("fmt_s(size)", 5, Context::Entry);
        assert_eq!(result.items[0].insert, "fmt_size");
    }

    #[test]
    fn members_depend_on_the_receiver() {
        let result = at_end("modified.", Context::Entry);
        assert_eq!(labels(&result), ["format", "unix", "to_string"]);
        assert_eq!(result.items[0].kind, ItemKind::Method);
        let result = at_end("modified.fo", Context::Entry);
        assert_eq!(result.replace, 9..11);
        assert_eq!(labels(&result), ["format"]);
        assert!(labels(&at_end("name.to_u", Context::Entry)).contains(&"to_upper"));
        assert!(labels(&at_end("\"abc\".to_l", Context::Entry)).contains(&"to_lower"));
        assert!(labels(&at_end("size.ab", Context::Entry)).contains(&"abs"));
        assert!(labels(&at_end("12.ab", Context::Entry)).contains(&"abs"));
        assert!(nothing(&at_end("entry.", Context::Entry)));
        // An unknown receiver gets every method once.
        let result = at_end("foo(1).to_", Context::Entry);
        let names = labels(&result);
        assert_eq!(names.iter().filter(|name| **name == "to_string").count(), 1);
        assert!(names.contains(&"to_upper") && !names.contains(&"name"));
        // Not after a range operator.
        assert!(nothing(&at_end("1..si", Context::Entry)));
    }

    #[test]
    fn nothing_inside_strings_and_comments() {
        for src in [
            "\"na",
            "'na",
            "`a${size}na",
            "// na",
            "/* na",
            "\"a\" + \"na",
        ] {
            assert!(nothing(&at_end(src, Context::Entry)), "{src:?}");
        }
        assert!(nothing(&completions("\"name\"", 3, Context::Entry)));
        // After a closed string or comment, and inside an interpolation, it works.
        for src in [
            "\"a\" + na",
            "/* a */ na",
            "// a\nna",
            "`a${na",
            "`a${size}` + na",
        ] {
            assert!(!nothing(&at_end(src, Context::Entry)), "{src:?}");
        }
    }

    #[test]
    fn local_names_are_offered() {
        let result = at_end("let base = stem(name);\nlet other = ba", Context::Entry);
        assert_eq!(result.items[0].label, "base");
        assert_eq!(result.items[0].detail, "local");
        // The word being declared is not offered to itself.
        let result = at_end("let ba", Context::Entry);
        assert!(result.items.iter().all(|item| item.label != "ba"));
        let result = at_end("fn twice(x) { x * 2 }\ntw", Context::Entry);
        assert_eq!(result.items[0].label, "twice");
    }

    #[test]
    fn numbers_and_unicode_are_safe() {
        assert!(nothing(&at_end("12", Context::Entry)));
        assert!(nothing(&at_end("1 + 3x", Context::Entry)));
        let src = "größe + na";
        let result = at_end(src, Context::Entry);
        assert_eq!(result.replace, src.len() - 2..src.len());
        // A cursor inside a multi-byte character is moved back.
        let result = completions("größe", 3, Context::Entry);
        assert_eq!(result.replace, 0..7);
        assert_eq!(completions("x", 99, Context::Entry).replace, 0..1);
    }

    #[test]
    fn mask_expressions_are_found() {
        let mask = "a[N][=pad_left(index, 3)]-[[][=\"]\"+name]x[=oops";
        let found: Vec<&str> = mask_expressions(mask)
            .iter()
            .map(|r| &mask[r.clone()])
            .collect();
        assert_eq!(found, ["pad_left(index, 3)", "\"]\"+name", "oops"]);
        assert!(mask_expressions("[N][C]").is_empty());
        assert!(mask_expressions("[").is_empty());
    }

    #[test]
    fn mask_completion_works_only_inside_an_expression() {
        let mask = "[N]_[=pad_left(ind";
        let result = mask_completions(mask, mask.len(), Context::Mask);
        assert_eq!(result.replace, mask.len() - 3..mask.len());
        assert_eq!(result.items[0].label, "index");
        assert!(
            mask_completions("[N]_na", 6, Context::Mask)
                .items
                .is_empty()
        );
        assert!(
            mask_completions("[=name]", 7, Context::Mask)
                .items
                .is_empty()
        );
        assert!(
            !mask_completions("[=name]", 6, Context::Mask)
                .items
                .is_empty()
        );
        let tokens = highlight_mask("[N][=name]");
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].range, 5..9);
    }

    fn sample_file() -> Entry {
        let mut entry = Entry {
            name: "report.pdf".into(),
            location: crate::Location::local("/t/report.pdf"),
            kind: crate::EntryKind::File,
            size: Some(1_500_000),
            modified: None,
            created: None,
            attrs: crate::Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        };
        entry.attrs.unix_mode = Some(0o100_644);
        entry.extra = crate::Properties::new([
            (
                "unix.inode".into(),
                crate::property::PropertyValue::UInt(42),
            ),
            (
                "x.custom".into(),
                crate::property::PropertyValue::text("yes"),
            ),
        ]);
        entry
    }

    fn find<'a>(result: &'a Completions, label: &str) -> &'a Item {
        result
            .items
            .iter()
            .find(|item| item.label == label)
            .unwrap_or_else(|| panic!("no item {label}"))
    }

    #[test]
    fn every_property_is_offered_with_its_value() {
        let file = sample_file();
        let declared = [PropertyDescriptor::new_static(
            "x.custom",
            "Custom",
            PropertyType::Text,
            "A property of the file system",
        )];
        let sample = EntrySample {
            declared: &declared,
            entry: Some(&file),
            formatter: None,
        };
        let result = completions_with("", 0, Context::Entry, &sample);
        for descriptor in property::standard() {
            let name = descriptor.key.as_str();
            let label = if registry::variable(Context::Entry, name).is_some() {
                name.to_owned()
            } else {
                format!("entry[\"{name}\"]")
            };
            let item = find(&result, &label);
            assert!(!item.doc.is_empty(), "{label}");
            assert!(item.value.is_some() != item.missing, "{label}");
        }
        assert_eq!(find(&result, "name").value.as_deref(), Some("report.pdf"));
        assert_eq!(find(&result, "is_dir").value.as_deref(), Some("false"));
        assert_eq!(
            find(&result, "entry[\"unix.mode\"]").value.as_deref(),
            Some("33188")
        );
        assert_eq!(
            find(&result, "entry[\"x.custom\"]").value.as_deref(),
            Some("yes")
        );
        assert!(find(&result, "entry[\"win.system\"]").missing);
        // Those the file has come first.
        let position = |label: &str| labels(&result).iter().position(|l| *l == label);
        assert!(position("entry[\"x.custom\"]") < position("entry[\"content_type\"]"));
        // Without a file there are no values and nothing is called missing.
        let plain = completions("", 0, Context::Entry);
        let item = find(&plain, "entry[\"unix.mode\"]");
        assert!(item.value.is_none() && !item.missing);
        // A variable is not offered twice, and user commands have no `entry`.
        assert!(!labels(&result).contains(&"entry[\"name\"]"));
        assert!(!labels(&at_end("", Context::UserCommand)).contains(&"entry[\"unix.mode\"]"));
    }

    #[test]
    fn properties_are_completed_inside_the_index_quotes() {
        let result = at_end("entry[\"unix.m", Context::Entry);
        assert_eq!(result.replace, 7..13);
        assert_eq!(result.items[0].label, "unix.mode");
        assert_eq!(result.items[0].insert, "unix.mode\"]");
        // With the closing quote already there, only the key is put in.
        let result = completions("entry[\"unix.m\"]", 13, Context::Entry);
        assert_eq!(result.items[0].insert, "unix.mode");
        assert_eq!(
            at_end("entry[\"", Context::Entry).items.len(),
            property::standard().len()
        );
        assert!(!nothing(&at_end("cursor[\"un", Context::UserCommand)));
        for src in [
            "\"unix.m",
            "x[\"unix",
            "entry[\"a\"] + \"unix",
            "// entry[\"un",
        ] {
            assert!(nothing(&at_end(src, Context::Entry)), "{src}");
        }
    }

    #[test]
    fn templates_complete_only_inside_placeholders() {
        let sample = EntrySample::default();
        let at_end = |text: &str| template_completions(text, text.len(), &sample);
        let result = at_end("{{x}} {name} {fmt_s");
        assert_eq!(result.items[0].label, "fmt_size");
        assert_eq!(result.replace, 14..19);
        for text in ["", "na", "{{na", "{name} na"] {
            assert!(nothing(&at_end(text)), "{text}");
        }
        let result = template_completions("{si}!", 3, &sample);
        assert_eq!(result.items[0].label, "size");
        assert!(nothing(&template_completions("{si}", 4, &sample)));
        assert_eq!(at_end("a {entry[\"unix.u").items[0].label, "unix.uid");
        assert_eq!(template_expressions("{{}} {a} {b"), [6..7, 10..11]);
        let tokens = highlight_template("size {size}");
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].range, 6..10);
    }
}
