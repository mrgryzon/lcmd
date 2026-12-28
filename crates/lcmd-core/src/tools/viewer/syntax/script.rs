//! The **script** family: languages with `#` comments, quoted strings, here
//! documents and variables: shell, Python, Ruby, Perl, PowerShell, Makefile,
//! Dockerfile, Nix, HCL (Terraform) and R. A language is a [`ScriptRules`]
//! table.
//!
//! What spans lines lives in the state: a string that goes on (its quote, how
//! many quote bytes close it, whether it is raw), a block comment or a POD
//! block, and a here document with its end word. The end word is kept in a
//! [`Word`] of at most 24 bytes; a longer marker is not tracked (the lines
//! after it are lexed as code), which keeps the state `Copy` and small.
//! Only the first here document of a line is tracked.
//!
//! Every search ahead on a line (the end of `${...}` or `$(...)`) looks at
//! most [`LOOKAHEAD`] bytes, so a line of unclosed openers stays linear.

use super::scan::{
    find, is_word, is_word_start, is_ws, looks_numeric, next_char, skip_ws, trim_end,
};
use super::{Carry, LexState, Sink, TokenKind, Word};

/// The most bytes a search for the end of `${`, `$(` looks ahead.
const LOOKAHEAD: usize = 256;

/// The here document ends at a line that is only its word, after optional
/// white space.
const HD_INDENT: u8 = 1;
/// The body is not expanded (the word was quoted).
const HD_RAW: u8 = 2;
/// The end line only has to start with the word (PowerShell `"@`).
const HD_PREFIX: u8 = 4;

/// Bit of [`LexState::indent`]: the multi-line string is raw (no escapes).
const STRING_RAW: u16 = 1;

/// How `$` is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dollar {
    /// `$` is an ordinary byte.
    None,
    /// Only `${...}` (Nix and HCL interpolation).
    Brace,
    /// `$name`, `${...}`, `$1` and the `specials`.
    Names,
}

/// Which here documents a language has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heredoc {
    None,
    /// `<<WORD`, `<<-WORD`, `<<'WORD'`, `<<"WORD"`, `<<\WORD`: any quoting of
    /// the word makes the body raw (shell, Dockerfile).
    Posix,
    /// The same, with `<<~WORD`; only a single-quoted word is raw (Ruby,
    /// Perl, HCL).
    Lang,
    /// `@"` ... `"@` and `@'` ... `'@` here-strings (PowerShell).
    HereString,
}

/// What distinguishes one script language from another.
#[derive(Clone, Copy, Debug)]
pub struct ScriptRules {
    /// Reserved words anywhere.
    pub keywords: &'static [&'static str],
    /// Reserved words only as the first word of a line (Dockerfile
    /// instructions, Makefile directives).
    pub line_keywords: &'static [&'static str],
    /// Words after which the next word is a name (`def`, `class`, `function`).
    pub named_after: &'static [&'static str],
    pub case_insensitive: bool,
    /// Bytes besides letters, digits and `_` inside a word (`-` in shell).
    pub word_extra: &'static [u8],
    /// `#` starts a comment.
    pub hash_comment: bool,
    /// ... only at the start of the line or after white space.
    pub hash_needs_space: bool,
    /// `//` starts a comment.
    pub slash_comment: bool,
    /// Block comment delimiters.
    pub block: Option<(&'static str, &'static str)>,
    /// POD or `=begin` blocks: the line prefix that opens one (`=` alone
    /// means `=` and a letter) and the one that ends it.
    pub pod: Option<(&'static str, &'static str)>,
    /// The bytes that open a string.
    pub quotes: &'static [u8],
    /// Quotes of strings without escapes.
    pub raw_quotes: &'static [u8],
    /// Quotes of strings in which variables are told apart.
    pub interpolating: &'static [u8],
    /// The escape byte (a backslash; a backtick in PowerShell), or 0.
    pub escape: u8,
    /// An open string goes on over lines.
    pub multiline: bool,
    /// A doubled quote inside a string is a quote (PowerShell).
    pub doubled_quote: bool,
    /// `"""` and `'''` strings (Python).
    pub triple: bool,
    /// Letters before a quote (`r"..."`, `b'...'`, `f"..."`).
    pub prefixes: bool,
    /// Nix's `''...''` strings.
    pub nix_strings: bool,
    pub heredoc: Heredoc,
    pub dollar: Dollar,
    /// Bytes after `$` that make a one-byte variable (`$@`, `$?`).
    pub specials: &'static [u8],
    /// Sigils other than `$` (`@` in Ruby, `@` and `%` in Perl).
    pub sigils: &'static [u8],
    /// Makefile `$(NAME)` variables and function calls.
    pub make_vars: bool,
    /// `:` inside a variable name (`$env:PATH`).
    pub var_colon: bool,
    /// The operators of an assignment; the name before one is a key.
    pub assign_ops: &'static [&'static str],
    /// White space may stand before the operator.
    pub assign_spaces: bool,
    /// Makefile `target: prerequisites` lines.
    pub targets: bool,
    /// Shell `name() {`.
    pub func_parens: bool,
    /// `-x` and `--long` options.
    pub options: bool,
    /// Ruby `:symbol`.
    pub symbols: bool,
    /// Python `@decorator`.
    pub decorators: bool,
    /// Bytes shown as punctuation.
    pub punct: &'static [u8],
}

impl ScriptRules {
    /// The starting point of the tables.
    pub const BASE: ScriptRules = ScriptRules {
        keywords: &[],
        line_keywords: &[],
        named_after: &[],
        case_insensitive: false,
        word_extra: b"",
        hash_comment: true,
        hash_needs_space: false,
        slash_comment: false,
        block: None,
        pod: None,
        quotes: b"\"'",
        raw_quotes: b"",
        interpolating: b"",
        escape: b'\\',
        multiline: false,
        doubled_quote: false,
        triple: false,
        prefixes: false,
        nix_strings: false,
        heredoc: Heredoc::None,
        dollar: Dollar::None,
        specials: b"",
        sigils: b"",
        make_vars: false,
        var_colon: false,
        assign_ops: &[],
        assign_spaces: false,
        targets: false,
        func_parens: false,
        options: false,
        symbols: false,
        decorators: false,
        punct: b"()[]{},;:=<>!",
    };
}

/// Words after which a new assignment may follow (`export A=1`, `ENV A=1`).
const DECLARATIONS: &[&str] = &[
    "export", "local", "readonly", "declare", "typeset", "env", "arg", "label", "override",
    "unexport", "private",
];

pub(crate) fn lex(
    rules: &ScriptRules,
    line: &str,
    mut state: LexState,
    out: &mut Sink<'_>,
) -> LexState {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = 0;
    match state.carry {
        Carry::Heredoc => match heredoc_line(rules, bytes, state, out) {
            Ok(next) => return next,
            Err(stop) => {
                at = stop;
                state = LexState::default();
            }
        },
        Carry::Block => {
            if rules.pod.is_some() {
                out.push(0, end, TokenKind::Comment);
                let closes = rules
                    .pod
                    .is_some_and(|(_, close)| bytes.starts_with(close.as_bytes()));
                return if closes { LexState::default() } else { state };
            }
            let close = rules.block.map_or("", |(_, close)| close);
            let Some(index) = find(bytes, 0, close.as_bytes()) else {
                out.push(0, end, TokenKind::Comment);
                return state;
            };
            at = index + close.len();
            out.push(0, at, TokenKind::Comment);
            state = LexState::default();
        }
        Carry::String => {
            let raw = state.indent & STRING_RAW != 0;
            let (stop, closed) = string_body(
                rules,
                bytes,
                0,
                0,
                state.quote,
                usize::from(state.depth),
                !raw,
                out,
            );
            if !closed {
                return state;
            }
            at = stop;
            state = LexState::default();
        }
        _ => {}
    }
    if at == 0
        && let Some((open, _)) = rules.pod
        && pod_opens(open, bytes)
    {
        out.push(0, end, TokenKind::Comment);
        return LexState {
            carry: Carry::Block,
            depth: 1,
            ..LexState::default()
        };
    }
    if at == 0 && rules.targets {
        at = make_target(bytes, out);
    }
    let mut cx = Cx {
        rules,
        bytes,
        at_start: true,
        first: at == 0,
        name_next: false,
        arith: 0,
        chain: false,
        pending: None,
    };
    while at < end {
        let byte = bytes[at];
        if is_ws(byte) {
            // After `A=1` another assignment may follow (`A=1 B=2 cmd`).
            if cx.chain {
                cx.chain = false;
                cx.at_start = true;
            }
            at += 1;
            continue;
        }
        let stmt = cx.at_start;
        let line_first = cx.first;
        let expecting_name = cx.name_next;
        cx.at_start = false;
        cx.first = false;
        cx.name_next = false;
        // Comments.
        if rules.hash_comment && byte == b'#' && cx.hash_starts_comment(at) {
            out.push(at, end, TokenKind::Comment);
            return cx.finish(state);
        }
        if rules.slash_comment && bytes[at..].starts_with(b"//") {
            out.push(at, end, TokenKind::Comment);
            return cx.finish(state);
        }
        if let Some((open, close)) = rules.block
            && bytes[at..].starts_with(open.as_bytes())
        {
            let from = at + open.len();
            if let Some(index) = find(bytes, from, close.as_bytes()) {
                let stop = index + close.len();
                out.push(at, stop, TokenKind::Comment);
                at = stop;
                continue;
            }
            out.push(at, end, TokenKind::Comment);
            return LexState {
                carry: Carry::Block,
                depth: 1,
                ..LexState::default()
            };
        }
        // Strings.
        if rules.quotes.contains(&byte) || (rules.nix_strings && bytes[at..].starts_with(b"''")) {
            match cx.string(at, at, false, out) {
                StringEnd::Closed(stop) => {
                    at = stop;
                    continue;
                }
                StringEnd::Open(open) => return open,
            }
        }
        // Here documents.
        if byte == b'<'
            && rules.heredoc != Heredoc::None
            && cx.arith == 0
            && cx.pending.is_none()
            && let Some(marker) = heredoc_marker(rules, bytes, at)
        {
            marker.push_spans(out);
            cx.pending = Some((marker.word, marker.flags));
            at = marker.end;
            continue;
        }
        if byte == b'@'
            && rules.heredoc == Heredoc::HereString
            && matches!(bytes.get(at + 1), Some(b'"' | b'\''))
            && skip_ws(bytes, at + 2) == end
        {
            let quote = bytes[at + 1];
            out.push(at, at + 2, TokenKind::Punctuation);
            let mut flags = HD_PREFIX;
            if quote == b'\'' {
                flags |= HD_RAW;
            }
            cx.pending = Some((Word::new(&[quote, b'@']), flags));
            break;
        }
        // Variables.
        if byte == b'$' || rules.sigils.contains(&byte) {
            if byte == b'$'
                && rules.dollar == Dollar::Names
                && !rules.make_vars
                && bytes.get(at + 1) == Some(&b'(')
            {
                let double = bytes.get(at + 2) == Some(&b'(');
                let stop = at + if double { 3 } else { 2 };
                if double {
                    cx.arith += 2;
                }
                out.push(at, stop, TokenKind::Punctuation);
                cx.at_start = true;
                at = stop;
                continue;
            }
            if let Some(stop) = variable(rules, bytes, at) {
                out.push(at, stop, TokenKind::Tag);
                at = stop;
                continue;
            }
        }
        // Numbers.
        if byte.is_ascii_digit()
            || (byte == b'.' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit))
        {
            let stop = number_end(bytes, at);
            if looks_numeric(&bytes[at..stop]) {
                out.push(at, stop, TokenKind::Number);
            }
            at = stop;
            continue;
        }
        // Words.
        if is_word_start(byte) {
            let stop = word_end(rules, bytes, at);
            // A string prefix: `r"..."`, `b'...'`.
            if rules.prefixes
                && stop - at <= 3
                && bytes
                    .get(stop)
                    .is_some_and(|quote| rules.quotes.contains(quote))
                && bytes[at..stop].iter().all(|b| b"rRbBfFuU".contains(b))
            {
                let raw = bytes[at..stop].iter().any(|b| matches!(b, b'r' | b'R'));
                match cx.string(at, stop, raw, out) {
                    StringEnd::Closed(stop) => {
                        at = stop;
                        continue;
                    }
                    StringEnd::Open(open) => return open,
                }
            }
            if stmt
                && !rules.assign_ops.is_empty()
                && let Some((op_start, op_end)) = assignment(rules, bytes, stop)
            {
                out.push(at, stop, TokenKind::Key);
                out.push(op_start, op_end, TokenKind::Punctuation);
                cx.chain = !rules.assign_spaces;
                at = op_end;
                continue;
            }
            let word = &bytes[at..stop];
            if expecting_name {
                out.push(at, stop, TokenKind::Tag);
            } else if is_keyword(rules, word, line_first) {
                out.push(at, stop, TokenKind::Keyword);
                if rules.assign_ops.is_empty() || !is_in(DECLARATIONS, word) {
                    cx.name_next = is_in_ci(rules, rules.named_after, word);
                } else {
                    cx.at_start = true;
                }
            } else if stmt && rules.func_parens && function_parens(bytes, stop) {
                out.push(at, stop, TokenKind::Tag);
            }
            at = stop;
            continue;
        }
        if byte == b'@' && rules.decorators && stmt {
            let mut stop = at + 1;
            while stop < end && (is_word(bytes[stop]) || bytes[stop] == b'.') {
                stop += 1;
            }
            out.push(at, stop, TokenKind::Tag);
            at = stop;
            continue;
        }
        if byte == b':'
            && rules.symbols
            && bytes.get(at + 1).is_some_and(|&next| is_word_start(next))
            && (at == 0 || !(is_word(bytes[at - 1]) || bytes[at - 1] == b':'))
        {
            let mut stop = at + 1;
            while stop < end && is_word(bytes[stop]) {
                stop += 1;
            }
            out.push(at, stop, TokenKind::Tag);
            at = stop;
            continue;
        }
        if byte == b'-'
            && rules.options
            && (at == 0 || is_ws(bytes[at - 1]))
            && option_end(bytes, at).is_some()
        {
            let stop = option_end(bytes, at).unwrap_or(at + 1);
            let kind = if is_keyword(rules, &bytes[at..stop], false) {
                TokenKind::Keyword
            } else {
                TokenKind::Key
            };
            out.push(at, stop, kind);
            at = stop;
            continue;
        }
        if rules.punct.contains(&byte) {
            let stop = at + 1;
            out.push(at, stop, TokenKind::Punctuation);
            match byte {
                b';' | b'&' | b'|' | b'{' => cx.at_start = true,
                b'(' => {
                    cx.at_start = true;
                    if cx.arith > 0
                        || bytes.get(stop) == Some(&b'(') && rules.dollar == Dollar::Names
                    {
                        cx.arith += 1;
                    }
                }
                b')' => cx.arith = cx.arith.saturating_sub(1),
                b',' if !rules.assign_ops.is_empty() => cx.at_start = true,
                _ => {}
            }
            at = stop;
            continue;
        }
        // An escaped byte, or any other byte.
        if rules.escape != 0 && byte == rules.escape {
            at = skip_escaped(bytes, at);
            continue;
        }
        at = next_char(bytes, at);
    }
    cx.finish(state)
}

/// The per-line lexing context.
struct Cx<'a> {
    rules: &'a ScriptRules,
    bytes: &'a [u8],
    /// A statement may start here (a name followed by `=` is a key).
    at_start: bool,
    /// Nothing but white space came before on the line.
    first: bool,
    /// The next word is a name (after `def`, `class`).
    name_next: bool,
    /// Open parentheses of an arithmetic expression (no here documents).
    arith: u32,
    /// An assignment without white space around its operator just ended.
    chain: bool,
    /// A here document that starts after this line.
    pending: Option<(Word, u8)>,
}

/// How a string that starts on a line ends.
enum StringEnd {
    Closed(usize),
    Open(LexState),
}

impl Cx<'_> {
    fn hash_starts_comment(&self, at: usize) -> bool {
        if !self.rules.hash_needs_space || at == 0 {
            return true;
        }
        matches!(self.bytes[at - 1], b' ' | b'\t' | b';' | b'&' | b'|' | b'(')
    }

    /// Lexes the string whose first byte (a prefix letter or the quote) is at
    /// `seg_start` and whose quote is at `quote_at`.
    fn string(
        &self,
        seg_start: usize,
        quote_at: usize,
        raw: bool,
        out: &mut Sink<'_>,
    ) -> StringEnd {
        let rules = self.rules;
        let bytes = self.bytes;
        let quote = bytes[quote_at];
        let mut count = 1;
        if rules.triple && bytes[quote_at..].starts_with(&[quote, quote, quote]) {
            count = 3;
        } else if rules.nix_strings && quote == b'\'' && bytes[quote_at..].starts_with(b"''") {
            count = 2;
        }
        let (stop, closed) = string_body(
            rules,
            bytes,
            seg_start,
            quote_at + count,
            quote,
            count,
            !raw,
            out,
        );
        if closed || (!rules.multiline && count == 1) {
            return StringEnd::Closed(stop);
        }
        StringEnd::Open(LexState {
            carry: Carry::String,
            quote,
            depth: u8::try_from(count).unwrap_or(1),
            indent: if raw { STRING_RAW } else { 0 },
            ..LexState::default()
        })
    }

    /// The state at the end of the line: a here document may follow.
    fn finish(&self, state: LexState) -> LexState {
        match self.pending {
            Some((word, flags)) => LexState {
                carry: Carry::Heredoc,
                word,
                depth: flags,
                ..LexState::default()
            },
            None => state,
        }
    }
}

fn is_in(list: &[&str], word: &[u8]) -> bool {
    list.iter()
        .any(|candidate| candidate.as_bytes().eq_ignore_ascii_case(word))
}

fn is_in_ci(rules: &ScriptRules, list: &[&str], word: &[u8]) -> bool {
    list.iter().any(|candidate| {
        if rules.case_insensitive {
            candidate.as_bytes().eq_ignore_ascii_case(word)
        } else {
            candidate.as_bytes() == word
        }
    })
}

fn is_keyword(rules: &ScriptRules, word: &[u8], line_first: bool) -> bool {
    is_in_ci(rules, rules.keywords, word)
        || (line_first && is_in_ci(rules, rules.line_keywords, word))
}

/// Where the word at `at` ends.
fn word_end(rules: &ScriptRules, bytes: &[u8], at: usize) -> usize {
    let mut stop = at;
    while stop < bytes.len() && (is_word(bytes[stop]) || rules.word_extra.contains(&bytes[stop])) {
        stop += 1;
    }
    stop
}

/// The end of the numeric run at `at`: letters, digits, `_`, `.` and the sign
/// of an exponent.
fn number_end(bytes: &[u8], at: usize) -> usize {
    let mut stop = at;
    while stop < bytes.len() {
        let byte = bytes[stop];
        let exponent_sign = matches!(byte, b'+' | b'-')
            && stop > at
            && matches!(bytes[stop - 1], b'e' | b'E')
            && bytes.get(stop + 1).is_some_and(u8::is_ascii_digit);
        if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.' || exponent_sign {
            stop += 1;
        } else {
            break;
        }
    }
    stop
}

/// The index after the escape byte at `at` and the character it escapes.
fn skip_escaped(bytes: &[u8], at: usize) -> usize {
    if at + 1 >= bytes.len() {
        bytes.len()
    } else {
        next_char(bytes, at + 1)
    }
}

/// The operator of an assignment after the name that ends at `name_end`: its
/// start and end.
fn assignment(rules: &ScriptRules, bytes: &[u8], name_end: usize) -> Option<(usize, usize)> {
    let from = if rules.assign_spaces {
        skip_ws(bytes, name_end)
    } else {
        name_end
    };
    let rest = &bytes[from..];
    // The longest operator that matches.
    let op = rules
        .assign_ops
        .iter()
        .filter(|op| rest.starts_with(op.as_bytes()))
        .max_by_key(|op| op.len())?;
    let after = from + op.len();
    if op.ends_with('=') && matches!(bytes.get(after), Some(b'=' | b'~' | b'>')) {
        return None;
    }
    Some((from, after))
}

/// Whether `(` `)` follow at `at` (after white space): a function definition.
fn function_parens(bytes: &[u8], at: usize) -> bool {
    let open = skip_ws(bytes, at);
    if bytes.get(open) != Some(&b'(') {
        return false;
    }
    let close = skip_ws(bytes, open + 1);
    bytes.get(close) == Some(&b')')
}

/// The end of the option at `at` (`-x`, `--long-name`), if it is one.
fn option_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut start = at + 1;
    if bytes.get(start) == Some(&b'-') {
        start += 1;
    }
    if !bytes.get(start).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut stop = start;
    while stop < bytes.len()
        && (bytes[stop].is_ascii_alphanumeric() || matches!(bytes[stop], b'-' | b'_'))
    {
        stop += 1;
    }
    Some(stop)
}

/// Whether a line opens a POD or `=begin` block.
fn pod_opens(open: &str, bytes: &[u8]) -> bool {
    if open == "=" {
        return bytes.first() == Some(&b'=') && bytes.get(1).is_some_and(u8::is_ascii_alphabetic);
    }
    bytes.starts_with(open.as_bytes()) && bytes.get(open.len()).is_none_or(|&next| !is_word(next))
}

/// The end of a `${...}` (or `$(...)` with `open` `(`) that starts at `at`,
/// looking ahead at most [`LOOKAHEAD`] bytes.
fn closing(bytes: &[u8], at: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0_u32;
    let limit = bytes.len().min(at + LOOKAHEAD);
    for (offset, &byte) in bytes[at..limit].iter().enumerate() {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(at + offset + 1);
            }
        }
    }
    None
}

/// The end of the variable that starts at `at` (`$`, or one of the sigils).
fn variable(rules: &ScriptRules, bytes: &[u8], at: usize) -> Option<usize> {
    let byte = bytes[at];
    let next = *bytes.get(at + 1)?;
    if byte == b'$' {
        match rules.dollar {
            Dollar::None => return None,
            Dollar::Brace => {
                return (next == b'{')
                    .then(|| closing(bytes, at + 1, b'{', b'}'))
                    .flatten();
            }
            Dollar::Names => {}
        }
        if next == b'{' {
            return closing(bytes, at + 1, b'{', b'}');
        }
        if rules.make_vars && next == b'(' {
            return closing(bytes, at + 1, b'(', b')');
        }
        if is_word_start(next) {
            let mut stop = at + 2;
            while stop < bytes.len() && is_word(bytes[stop]) {
                stop += 1;
            }
            while rules.var_colon
                && bytes.get(stop) == Some(&b':')
                && bytes.get(stop + 1).is_some_and(|&b| is_word_start(b))
            {
                stop += 1;
                while stop < bytes.len() && is_word(bytes[stop]) {
                    stop += 1;
                }
            }
            return Some(stop);
        }
        if next.is_ascii_digit() || rules.specials.contains(&next) {
            return Some(at + 2);
        }
        return None;
    }
    // Another sigil: not in the middle of a word.
    if at > 0 && is_word(bytes[at - 1]) {
        return None;
    }
    let from = if next == byte { at + 2 } else { at + 1 };
    if !bytes.get(from).is_some_and(|&b| is_word_start(b)) {
        return None;
    }
    let mut stop = from + 1;
    while stop < bytes.len() && is_word(bytes[stop]) {
        stop += 1;
    }
    Some(stop)
}

/// Lexes the body of a string from `from` on (the quote that opened it is
/// before `from`; `seg_start` is where the string's first span starts).
/// Returns where it ends and whether it was closed.
#[allow(clippy::too_many_arguments)]
fn string_body(
    rules: &ScriptRules,
    bytes: &[u8],
    seg_start: usize,
    from: usize,
    quote: u8,
    count: usize,
    expand: bool,
    out: &mut Sink<'_>,
) -> (usize, bool) {
    let raw_quote = rules.raw_quotes.contains(&quote);
    let escapes = rules.escape != 0 && expand && !raw_quote;
    let interpolate = expand && (quote == 0 || rules.interpolating.contains(&quote));
    let mut at = from;
    let mut seg = seg_start;
    while at < bytes.len() {
        let byte = bytes[at];
        if escapes && byte == rules.escape {
            at = skip_escaped(bytes, at);
            continue;
        }
        if quote != 0 && byte == quote {
            if count == 1 {
                if rules.doubled_quote && bytes.get(at + 1) == Some(&quote) {
                    at += 2;
                    continue;
                }
                at += 1;
                out.push(seg, at, TokenKind::String);
                return (at, true);
            }
            if bytes[at..]
                .iter()
                .take(count)
                .filter(|&&b| b == quote)
                .count()
                == count
            {
                at += count;
                out.push(seg, at, TokenKind::String);
                return (at, true);
            }
        }
        if interpolate
            && (byte == b'$' || rules.sigils.contains(&byte))
            && let Some(stop) = variable(rules, bytes, at)
        {
            out.push(seg, at, TokenKind::String);
            out.push(at, stop, TokenKind::Tag);
            at = stop;
            seg = stop;
            continue;
        }
        at += 1;
    }
    out.push(seg, bytes.len(), TokenKind::String);
    (bytes.len(), false)
}

/// A line of a here document: the state for the next line while it goes on, or
/// where lexing of the line goes on after the end word.
fn heredoc_line(
    rules: &ScriptRules,
    bytes: &[u8],
    state: LexState,
    out: &mut Sink<'_>,
) -> Result<LexState, usize> {
    let end = bytes.len();
    let word = state.word.as_bytes();
    let flags = state.depth;
    let from = if flags & HD_INDENT != 0 {
        skip_ws(bytes, 0)
    } else {
        0
    };
    let rest = &bytes[from..];
    let ends = if flags & HD_PREFIX != 0 {
        rest.starts_with(word)
    } else {
        rest == word || rest.strip_suffix(b"\r") == Some(word)
    };
    if ends {
        out.push(from, from + word.len(), TokenKind::Tag);
        // Code may follow a here-string's end (`"@ | Out-File x`).
        return Err(if flags & HD_PREFIX != 0 {
            from + word.len()
        } else {
            end
        });
    }
    if flags & HD_RAW != 0 {
        out.push(0, end, TokenKind::String);
    } else {
        string_body(rules, bytes, 0, 0, 0, 1, true, out);
    }
    Ok(state)
}

/// A here-document marker found by [`heredoc_marker`].
struct Marker {
    /// The first `<` of `<<`.
    start: usize,
    word_start: usize,
    word_end: usize,
    /// Where the marker ends (after the closing quote).
    end: usize,
    word: Word,
    flags: u8,
}

impl Marker {
    fn push_spans(&self, out: &mut Sink<'_>) {
        out.push(self.start, self.word_start, TokenKind::Punctuation);
        out.push(self.word_start, self.word_end, TokenKind::Tag);
        out.push(self.word_end, self.end, TokenKind::Punctuation);
    }
}

/// Reads a here-document marker at `at` (the first `<` of `<<`).
fn heredoc_marker(rules: &ScriptRules, bytes: &[u8], at: usize) -> Option<Marker> {
    if !bytes[at..].starts_with(b"<<") || (at > 0 && bytes[at - 1] == b'<') {
        return None;
    }
    let mut at_flag = at + 2;
    let mut flags = 0;
    match bytes.get(at_flag)? {
        b'<' => return None,
        b'-' => {
            flags |= HD_INDENT;
            at_flag += 1;
        }
        b'~' if rules.heredoc == Heredoc::Lang => {
            flags |= HD_INDENT;
            at_flag += 1;
        }
        _ => {}
    }
    let mut word_start = at_flag;
    let mut quote = 0;
    match bytes.get(word_start)? {
        b'\'' => {
            quote = b'\'';
            flags |= HD_RAW;
            word_start += 1;
        }
        b'"' => {
            quote = b'"';
            if rules.heredoc == Heredoc::Posix {
                flags |= HD_RAW;
            }
            word_start += 1;
        }
        b'\\' if rules.heredoc == Heredoc::Posix => {
            flags |= HD_RAW;
            word_start += 1;
        }
        _ => {}
    }
    if !bytes
        .get(word_start)
        .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_')
    {
        return None;
    }
    let mut word_end = word_start;
    while word_end < bytes.len()
        && (bytes[word_end].is_ascii_alphanumeric() || bytes[word_end] == b'_')
    {
        word_end += 1;
    }
    if word_end - word_start > Word::CAPACITY {
        return None;
    }
    let mut end = word_end;
    if quote != 0 {
        if bytes.get(word_end) != Some(&quote) {
            return None;
        }
        end += 1;
    }
    Some(Marker {
        start: at,
        word_start,
        word_end,
        end,
        word: Word::new(&bytes[word_start..word_end]),
        flags,
    })
}

/// A Makefile line `targets: prerequisites` (not an assignment, not a recipe
/// line): the targets are tags. Returns where lexing goes on.
fn make_target(bytes: &[u8], out: &mut Sink<'_>) -> usize {
    if bytes.first().is_none_or(|&b| is_ws(b) || b == b'#') {
        return 0;
    }
    let mut depth = 0_u32;
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b'(' | b'{' => depth += 1,
            b')' | b'}' => depth = depth.saturating_sub(1),
            b'#' | b'=' if depth == 0 => return 0,
            b':' if depth == 0 => {
                if bytes[at + 1..].starts_with(b"=") || bytes[at + 1..].starts_with(b":=") {
                    return 0;
                }
                let name_end = trim_end(bytes, 0, at);
                if name_end == 0 {
                    return 0;
                }
                out.push(0, name_end, TokenKind::Tag);
                let colons = if bytes.get(at + 1) == Some(&b':') {
                    2
                } else {
                    1
                };
                out.push(at, at + colons, TokenKind::Punctuation);
                return at + colons;
            }
            _ => {}
        }
    }
    0
}

// ----- the languages -------------------------------------------------------------

/// Shell: sh, bash, zsh, ksh and fish.
pub static SHELL: ScriptRules = ScriptRules {
    keywords: &[
        "if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until",
        "do", "done", "in", "function", "time", "return", "exit", "break", "continue", "source",
        "alias", "unalias", "export", "local", "readonly", "declare", "typeset", "set", "unset",
        "shift", "eval", "exec", "trap", "cd", "echo", "printf", "read", "test", "true", "false",
        "end", "switch", "and", "or", "not",
    ],
    named_after: &["function"],
    word_extra: b"-./+~@:,%",
    hash_needs_space: true,
    quotes: b"\"'`",
    raw_quotes: b"'",
    interpolating: b"\"",
    multiline: true,
    heredoc: Heredoc::Posix,
    dollar: Dollar::Names,
    specials: b"@?$#*!-",
    assign_ops: &["=", "+="],
    func_parens: true,
    options: true,
    punct: b";|&()<>{}[]=!",
    ..ScriptRules::BASE
};

/// Python.
pub static PYTHON: ScriptRules = ScriptRules {
    keywords: &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
        "try", "while", "with", "yield",
    ],
    named_after: &["def", "class"],
    triple: true,
    prefixes: true,
    decorators: true,
    punct: b"()[]{},;:=<>!",
    ..ScriptRules::BASE
};

/// Ruby.
pub static RUBY: ScriptRules = ScriptRules {
    keywords: &[
        "alias",
        "and",
        "begin",
        "BEGIN",
        "break",
        "case",
        "class",
        "def",
        "defined",
        "do",
        "else",
        "elsif",
        "end",
        "END",
        "ensure",
        "false",
        "for",
        "if",
        "in",
        "module",
        "next",
        "nil",
        "not",
        "or",
        "redo",
        "rescue",
        "retry",
        "return",
        "self",
        "super",
        "then",
        "true",
        "undef",
        "unless",
        "until",
        "when",
        "while",
        "yield",
        "require",
        "require_relative",
        "include",
        "extend",
        "attr_accessor",
        "attr_reader",
        "attr_writer",
        "private",
        "protected",
        "public",
        "raise",
        "lambda",
        "proc",
    ],
    named_after: &["def", "class", "module"],
    quotes: b"\"'`",
    raw_quotes: b"",
    interpolating: b"\"`",
    pod: Some(("=begin", "=end")),
    heredoc: Heredoc::Lang,
    dollar: Dollar::Names,
    specials: b"!@&~/,;.<>*$?:",
    sigils: b"@",
    symbols: true,
    punct: b"()[]{},;=<>!",
    ..ScriptRules::BASE
};

/// Perl.
pub static PERL: ScriptRules = ScriptRules {
    keywords: &[
        "my", "our", "local", "use", "no", "package", "sub", "if", "elsif", "else", "unless",
        "while", "until", "for", "foreach", "return", "last", "next", "redo", "do", "eval", "die",
        "warn", "print", "printf", "say", "require", "BEGIN", "END", "split", "join", "push",
        "pop", "shift", "unshift", "keys", "values", "defined", "undef", "ref", "bless", "scalar",
        "sort", "map", "grep", "open", "close", "and", "or", "not", "xor", "eq", "ne", "lt", "gt",
        "le", "ge", "cmp", "x",
    ],
    named_after: &["sub", "package"],
    hash_needs_space: true,
    quotes: b"\"'`",
    raw_quotes: b"",
    interpolating: b"\"`",
    pod: Some(("=", "=cut")),
    heredoc: Heredoc::Lang,
    dollar: Dollar::Names,
    specials: b"@!&/,;.\\#",
    sigils: b"@%",
    punct: b"()[]{},;=<>!",
    ..ScriptRules::BASE
};

/// PowerShell.
pub static POWERSHELL: ScriptRules = ScriptRules {
    keywords: &[
        "begin",
        "break",
        "catch",
        "class",
        "continue",
        "data",
        "do",
        "dynamicparam",
        "else",
        "elseif",
        "end",
        "enum",
        "exit",
        "filter",
        "finally",
        "for",
        "foreach",
        "function",
        "if",
        "in",
        "param",
        "process",
        "return",
        "switch",
        "throw",
        "trap",
        "try",
        "until",
        "using",
        "while",
        "workflow",
        "-eq",
        "-ne",
        "-gt",
        "-ge",
        "-lt",
        "-le",
        "-like",
        "-notlike",
        "-match",
        "-notmatch",
        "-contains",
        "-notcontains",
        "-in",
        "-notin",
        "-is",
        "-isnot",
        "-as",
        "-and",
        "-or",
        "-xor",
        "-not",
        "-replace",
        "-split",
        "-join",
    ],
    named_after: &["function", "filter", "workflow", "class"],
    case_insensitive: true,
    word_extra: b"-",
    block: Some(("<#", "#>")),
    raw_quotes: b"'",
    interpolating: b"\"",
    escape: b'`',
    multiline: true,
    doubled_quote: true,
    heredoc: Heredoc::HereString,
    dollar: Dollar::Names,
    specials: b"?^$",
    var_colon: true,
    options: true,
    punct: b"()[]{},;|=",
    ..ScriptRules::BASE
};

/// Makefile.
pub static MAKEFILE: ScriptRules = ScriptRules {
    line_keywords: &[
        "ifeq", "ifneq", "ifdef", "ifndef", "else", "endif", "include", "sinclude", "define",
        "endef", "export", "unexport", "override", "vpath", "undefine", "private",
    ],
    word_extra: b"-./",
    quotes: b"\"'",
    raw_quotes: b"'",
    interpolating: b"\"",
    dollar: Dollar::Names,
    specials: b"@<^?*+%|",
    make_vars: true,
    assign_ops: &[":=", "::=", ":::=", "?=", "+=", "!=", "="],
    assign_spaces: true,
    targets: true,
    options: true,
    punct: b";|&()<>{}[]=:",
    ..ScriptRules::BASE
};

/// Dockerfile and Containerfile.
pub static DOCKERFILE: ScriptRules = ScriptRules {
    keywords: &["as"],
    line_keywords: &[
        "from",
        "run",
        "cmd",
        "label",
        "maintainer",
        "expose",
        "env",
        "add",
        "copy",
        "entrypoint",
        "volume",
        "user",
        "workdir",
        "arg",
        "onbuild",
        "stopsignal",
        "healthcheck",
        "shell",
    ],
    case_insensitive: true,
    word_extra: b"-./:@",
    hash_needs_space: true,
    quotes: b"\"'",
    raw_quotes: b"'",
    interpolating: b"\"",
    heredoc: Heredoc::Posix,
    dollar: Dollar::Names,
    specials: b"@?$#*!-",
    assign_ops: &["="],
    options: true,
    punct: b";|&()<>{}[]=",
    ..ScriptRules::BASE
};

/// Nix.
pub static NIX: ScriptRules = ScriptRules {
    keywords: &[
        "let", "in", "if", "then", "else", "with", "rec", "inherit", "import", "assert", "or",
        "true", "false", "null",
    ],
    word_extra: b"-'.",
    block: Some(("/*", "*/")),
    raw_quotes: b"",
    quotes: b"\"",
    interpolating: b"\"'",
    multiline: true,
    nix_strings: true,
    dollar: Dollar::Brace,
    assign_ops: &["="],
    assign_spaces: true,
    punct: b"()[]{},;:=",
    ..ScriptRules::BASE
};

/// HCL and Terraform.
pub static HCL: ScriptRules = ScriptRules {
    keywords: &[
        "resource",
        "data",
        "variable",
        "output",
        "module",
        "provider",
        "locals",
        "terraform",
        "required_providers",
        "backend",
        "dynamic",
        "content",
        "lifecycle",
        "provisioner",
        "connection",
        "depends_on",
        "moved",
        "import",
        "check",
        "for",
        "in",
        "if",
        "else",
        "endif",
        "true",
        "false",
        "null",
    ],
    word_extra: b"-.",
    slash_comment: true,
    block: Some(("/*", "*/")),
    quotes: b"\"",
    interpolating: b"\"",
    heredoc: Heredoc::Lang,
    dollar: Dollar::Brace,
    assign_ops: &["="],
    assign_spaces: true,
    punct: b"()[]{},:=<>!",
    ..ScriptRules::BASE
};

/// R.
pub static R: ScriptRules = ScriptRules {
    keywords: &[
        "if",
        "else",
        "repeat",
        "while",
        "function",
        "for",
        "next",
        "break",
        "TRUE",
        "FALSE",
        "NULL",
        "NA",
        "NA_integer_",
        "NA_real_",
        "NA_character_",
        "Inf",
        "NaN",
        "in",
        "library",
        "require",
        "return",
    ],
    word_extra: b".",
    multiline: true,
    assign_ops: &["<<-", "<-", "="],
    assign_spaces: true,
    punct: b"()[]{},;=<>|&!",
    ..ScriptRules::BASE
};
