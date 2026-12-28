//! The **C-like** family: one lexer for the languages of the braces and
//! semicolons tradition: C, C++, Rust, Go, Java, C#, JavaScript, TypeScript,
//! Kotlin, Swift, Dart, PHP, CSS and SCSS, SQL and Lua. A language
//! is a [`ClikeRules`] table (comment markers, quote kinds, raw strings,
//! keywords, ...). Colouring is by token only: comments, strings, numbers,
//! keywords, a few lexical names (preprocessor directives, attributes and
//! annotations, Rust macros and lifetimes, PHP and SCSS variables, CSS
//! properties) and punctuation. Nothing that needs a parser (types, function
//! calls) is coloured.
//!
//! What spans lines lives in the [`LexState`]:
//!
//! * a block comment is [`Carry::Block`] with its nesting `depth` (Rust, Swift
//!   and Kotlin nest; the depth is at most [`MAX_NESTING`], a deeper opener is
//!   not counted); a Lua long comment `--[==[ ... ]==]` keeps its level in the
//!   count (see below);
//! * a string that goes on is [`Carry::String`] with its `quote` (`"`, `'`,
//!   `` ` ``, `[` for a Lua long string, `$` for a SQL dollar-quoted string),
//!   `flags` and a `count` (both packed into `indent`: the flag bits low, the
//!   count in the high byte; Rust's number of `#`, Lua's number of `=`) and a
//!   `word` (the delimiter of a C++ raw string `R"delim(`, at most 16 bytes, or
//!   the tag of a dollar-quoted string);
//! * a PHP heredoc is [`Carry::Heredoc`] with its end word;
//! * JavaScript template strings: while lexing the code of a `${ ... }` the
//!   state keeps a stack of the open braces in `braces` (a sentinel bit
//!   followed by one bit per brace, 1 for an interpolation, at most 15
//!   entries; a deeper `${` stays plain text, a deeper plain `{` is counted in
//!   `aux`), so a `}` that closes an interpolation returns to the string;
//! * the regular-expression rule keeps one bit, [`F_VALUE`], in `indent`;
//! * CSS keeps its brace depth in `aux`.
//!
//! **Regular expression or division.** A `/` that is not a comment starts a
//! regular expression (JavaScript, TypeScript) only when the token before it,
//! on this line or an earlier one, does not end a value: a word that is not
//! one of [`REGEX_AFTER`] (`return`, `typeof`, `case`, ...), a number, a
//! string, a regular expression or a closing `)`, `]` or `}` all end a value,
//! so `a / b / c`, `)/2` and `x++ / 2` divide while `x = /re/g` and
//! `return /re/` are regular expressions. A `/` right after `<` (JSX `</div>`)
//! divides. A regular expression is searched at most [`REGEX_LOOKAHEAD`] bytes
//! ahead and must close on its line, otherwise the `/` is an operator.
//!
//! **Bounds.** Every search ahead on a line stays within a fixed number of
//! bytes (character literals, regular expressions, CSS declarations, the run of
//! `#` of a raw string, a PHP `$$$` run), so a line of unclosed openers stays linear.

use super::scan::{is_word, is_word_start, is_ws, next_char, skip_ws};
use super::{Carry, LexState, Sink, TokenKind, Word};

/// The most bytes a search for the end of a construct looks ahead.
const LOOKAHEAD: usize = 256;
/// The most bytes a regular expression may take.
const REGEX_LOOKAHEAD: usize = 512;
/// The deepest nesting of block comments that is counted.
pub(crate) const MAX_NESTING: u8 = 32;
/// The most `#` of a Rust or Swift raw string, and `=` of a Lua long bracket.
const MAX_LEVEL: usize = 255;
/// The longest delimiter of a C++ raw string (`R"delim(`), by the standard.
const MAX_CPP_DELIM: usize = 16;
/// The longest tag of a dollar-quoted SQL string.
const MAX_DOLLAR_TAG: usize = 16;

/// Bit of [`LexState::indent`]: the token before ends a value (a division
/// follows, not a regular expression).
const F_VALUE: u16 = 1;
/// The string has no escapes.
const F_RAW: u16 = 2;
/// The string is closed by three quotes.
const F_TRIPLE: u16 = 4;
/// A doubled quote inside the string stands for one quote.
const F_DOUBLED: u16 = 8;
/// A C++ raw string: closed by `)`, its delimiter and `"`.
const F_CPP: u16 = 16;
/// A raw string whose closing quote is followed by `count` hash signs.
const F_HASHES: u16 = 32;
/// The count lives in the bits above the flags.
const COUNT_SHIFT: u32 = 8;
const FLAGS_MASK: u16 = (1 << COUNT_SHIFT) - 1;

/// What the single quote is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Single {
    /// Not a quote.
    None,
    /// A string quote (JavaScript, PHP, SQL, Lua, CSS, Dart).
    String,
    /// A character literal (C, C++, Java, C#, Go, Kotlin).
    Char,
    /// A character literal, or a lifetime or label (Rust).
    CharOrLifetime,
}

/// What the backtick is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backtick {
    None,
    /// A raw string over lines (Go).
    Raw,
    /// A template string with `${...}` (JavaScript, TypeScript).
    Template,
    /// A quoted name (SQL, Kotlin, Swift).
    Ident,
}

/// Raw string syntaxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawStrings {
    None,
    /// `r"..."`, `r#"..."#`, `br"..."` and the prefixes `b` and `c`.
    Rust,
    /// `R"delim(...)delim"` with the prefixes `L`, `u`, `U` and `u8`.
    Cpp,
    /// `#"..."#`, `##"..."##` (and `#"""` ... `"""#`).
    Swift,
}

/// The style-sheet languages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Css {
    No,
    Plain,
    /// SCSS: `//` comments, `$variables`, `#{...}`.
    Scss,
}

/// What distinguishes one C-like language from another.
#[derive(Clone, Copy, Debug)]
pub struct ClikeRules {
    pub keywords: &'static [&'static str],
    pub case_insensitive: bool,
    /// Bytes besides letters, digits and `_` inside a word (`$` in
    /// JavaScript, `-` in CSS).
    pub word_extra: &'static [u8],
    /// `//` comments.
    pub slash_comment: bool,
    /// `--` comments (SQL, Lua).
    pub dash_comment: bool,
    /// `#` comments (PHP; `#[` there is an attribute).
    pub hash_comment: bool,
    /// `/* */` comments.
    pub block_comment: bool,
    /// Block comments nest.
    pub nested_comments: bool,
    /// Lua `[[ ]]` and `[==[ ]==]` strings and `--[[ ]]` comments.
    pub lua_long: bool,
    pub single: Single,
    /// `"` opens a string.
    pub double: bool,
    pub backtick: Backtick,
    /// Quotes that may also be tripled (`"""`).
    pub triple: &'static [u8],
    /// Triple-quoted strings have no escapes (Kotlin, C#).
    pub triple_raw: bool,
    /// Backslash escapes in strings.
    pub escapes: bool,
    /// A doubled quote inside a string is a quote, and the string may go on
    /// over lines (SQL).
    pub doubled_quote: bool,
    /// Every string may go on over lines (Rust, PHP).
    pub multiline_strings: bool,
    pub raw: RawStrings,
    /// `r"..."` and `R'...'` without escapes (Dart).
    pub r_prefix: bool,
    /// C# `@"..."` and `$"..."`.
    pub verbatim: bool,
    /// PHP `<<<WORD` here documents.
    pub heredoc: bool,
    /// SQL `$$ ... $$` and `$tag$ ... $tag$`.
    pub dollar_quote: bool,
    /// A `/` may start a regular expression.
    pub regex: bool,
    /// `${...}` inside backtick strings (needs `Backtick::Template`).
    pub template: bool,
    /// `#include`, `#define`, ... at the start of a line.
    pub preprocessor: bool,
    /// `#[...]` and `#![...]` attributes.
    pub hash_attr: bool,
    /// `@Name` annotations and decorators.
    pub annotations: bool,
    /// `name!(...)` macro calls (Rust).
    pub macros: bool,
    /// `$name` variables (PHP).
    pub variables: bool,
    /// `<?php`, `<?=` and `?>`.
    pub php_tags: bool,
    /// A first line `#!...` is a comment.
    pub shebang: bool,
    pub css: Css,
}

impl ClikeRules {
    /// The starting point of the tables.
    pub const BASE: ClikeRules = ClikeRules {
        keywords: &[],
        case_insensitive: false,
        word_extra: b"",
        slash_comment: true,
        dash_comment: false,
        hash_comment: false,
        block_comment: true,
        nested_comments: false,
        lua_long: false,
        single: Single::String,
        double: true,
        backtick: Backtick::None,
        triple: b"",
        triple_raw: false,
        escapes: true,
        doubled_quote: false,
        multiline_strings: false,
        raw: RawStrings::None,
        r_prefix: false,
        verbatim: false,
        heredoc: false,
        dollar_quote: false,
        regex: false,
        template: false,
        preprocessor: false,
        hash_attr: false,
        annotations: false,
        macros: false,
        variables: false,
        php_tags: false,
        shebang: false,
        css: Css::No,
    };
}

// ----- the tables -------------------------------------------------------------

#[rustfmt::skip]
const C_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else",
    "enum", "extern", "float", "for", "goto", "if", "inline", "int", "long", "register",
    "restrict", "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef",
    "union", "unsigned", "void", "volatile", "while", "_Bool", "_Complex", "_Atomic",
    "_Alignas", "_Alignof", "_Generic", "_Noreturn", "_Static_assert", "_Thread_local", "bool",
    "true", "false", "NULL", "nullptr", "alignas", "alignof", "static_assert", "thread_local",
    "typeof", "constexpr",
];

#[rustfmt::skip]
const CPP_KEYWORDS: &[&str] = &[
    "alignas", "alignof", "and", "and_eq", "asm", "auto", "bitand", "bitor", "bool", "break",
    "case", "catch", "char", "char8_t", "char16_t", "char32_t", "class", "compl", "concept",
    "const", "consteval", "constexpr", "constinit", "const_cast", "continue", "co_await",
    "co_return", "co_yield", "decltype", "default", "delete", "do", "double", "dynamic_cast",
    "else", "enum", "explicit", "export", "extern", "false", "final", "float", "for", "friend",
    "goto", "if", "inline", "int", "long", "mutable", "namespace", "new", "noexcept", "not",
    "not_eq", "nullptr", "operator", "or", "or_eq", "override", "private", "protected",
    "public", "register", "reinterpret_cast", "requires", "return", "short", "signed", "sizeof",
    "static", "static_assert", "static_cast", "struct", "switch", "template", "this",
    "thread_local", "throw", "true", "try", "typedef", "typeid", "typename", "union",
    "unsigned", "using", "virtual", "void", "volatile", "wchar_t", "while", "xor", "xor_eq",
    "NULL",
];

#[rustfmt::skip]
const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
    "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
    "type", "unsafe", "use", "where", "while", "union", "macro_rules", "yield", "bool", "char",
    "str", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128",
    "usize", "f32", "f64",
];

#[rustfmt::skip]
const GO_KEYWORDS: &[&str] = &[
    "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough",
    "for", "func", "go", "goto", "if", "import", "interface", "map", "package", "range",
    "return", "select", "struct", "switch", "type", "var", "true", "false", "nil", "iota",
    "any", "bool", "byte", "comparable", "complex64", "complex128", "error", "float32",
    "float64", "int", "int8", "int16", "int32", "int64", "rune", "string", "uint", "uint8",
    "uint16", "uint32", "uint64", "uintptr",
];

#[rustfmt::skip]
const JAVA_KEYWORDS: &[&str] = &[
    "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class", "const",
    "continue", "default", "do", "double", "else", "enum", "extends", "final", "finally",
    "float", "for", "goto", "if", "implements", "import", "instanceof", "int", "interface",
    "long", "native", "new", "package", "private", "protected", "public", "return", "short",
    "static", "strictfp", "super", "switch", "synchronized", "this", "throw", "throws",
    "transient", "try", "void", "volatile", "while", "true", "false", "null", "var", "record",
    "sealed", "permits", "yield",
];

#[rustfmt::skip]
const CSHARP_KEYWORDS: &[&str] = &[
    "abstract", "as", "base", "bool", "break", "byte", "case", "catch", "char", "checked",
    "class", "const", "continue", "decimal", "default", "delegate", "do", "double", "else",
    "enum", "event", "explicit", "extern", "false", "finally", "fixed", "float", "for",
    "foreach", "goto", "if", "implicit", "in", "int", "interface", "internal", "is", "lock",
    "long", "namespace", "new", "null", "object", "operator", "out", "override", "params",
    "private", "protected", "public", "readonly", "ref", "return", "sbyte", "sealed", "short",
    "sizeof", "stackalloc", "static", "string", "struct", "switch", "this", "throw", "true",
    "try", "typeof", "uint", "ulong", "unchecked", "unsafe", "ushort", "using", "virtual",
    "void", "volatile", "while", "async", "await", "var", "dynamic", "record", "yield",
    "partial", "nameof", "init",
];

#[rustfmt::skip]
const JS_KEYWORDS: &[&str] = &[
    "as", "from",
    "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
    "default", "delete", "do", "else", "export", "extends", "false", "finally", "for",
    "function", "if", "import", "in", "instanceof", "let", "new", "null", "of", "return",
    "static", "super", "switch", "this", "throw", "true", "try", "typeof", "undefined", "var",
    "void", "while", "with", "yield",
];

#[rustfmt::skip]
const TS_KEYWORDS: &[&str] = &[
    "from",
    "abstract", "any", "as", "async", "await", "bigint", "boolean", "break", "case", "catch",
    "class", "const", "continue", "debugger", "declare", "default", "delete", "do", "else",
    "enum", "export", "extends", "false", "finally", "for", "function", "if", "implements",
    "import", "in", "infer", "instanceof", "interface", "is", "keyof", "let", "module",
    "namespace", "never", "new", "null", "number", "object", "of", "override", "private",
    "protected", "public", "readonly", "return", "satisfies", "static", "string", "super",
    "switch", "symbol", "this", "throw", "true", "try", "type", "typeof", "undefined",
    "unknown", "var", "void", "while", "with", "yield",
];

#[rustfmt::skip]
const KOTLIN_KEYWORDS: &[&str] = &[
    "abstract", "actual", "annotation", "as", "break", "by", "catch", "class", "companion",
    "const", "constructor", "continue", "crossinline", "data", "do", "else", "enum", "expect",
    "external", "false", "final", "finally", "for", "fun", "if", "in", "infix", "init",
    "import", "inline", "inner", "interface", "internal", "is", "lateinit", "noinline", "null", "object",
    "open", "operator", "out", "override", "package", "private", "protected", "public",
    "reified", "return", "sealed", "super", "suspend", "tailrec", "this", "throw", "true",
    "try", "typealias", "val", "var", "vararg", "when", "while",
];

#[rustfmt::skip]
const SWIFT_KEYWORDS: &[&str] = &[
    "actor", "any", "as", "associatedtype", "async", "await", "break", "case", "catch", "class",
    "continue", "convenience", "default", "defer", "deinit", "didSet", "do", "dynamic", "else",
    "enum", "extension", "fallthrough", "false", "fileprivate", "final", "for", "func", "guard",
    "if", "import", "in", "indirect", "init", "inout", "internal", "is", "lazy", "let",
    "mutating", "nil", "nonmutating", "open", "operator", "override", "private", "protocol",
    "public", "repeat", "required", "rethrows", "return", "self", "Self", "some", "static",
    "struct", "subscript", "super", "switch", "throw", "throws", "true", "try", "typealias",
    "unowned", "var", "weak", "where", "while", "willSet",
];

#[rustfmt::skip]
const DART_KEYWORDS: &[&str] = &[
    "abstract", "as", "assert", "async", "await", "bool", "break", "case", "catch", "class",
    "const", "continue", "covariant", "default", "deferred", "do", "double", "dynamic", "else",
    "enum", "export", "extends", "extension", "external", "factory", "false", "final",
    "finally", "for", "Function", "if", "implements", "import", "in", "int", "interface", "is",
    "late", "library", "mixin", "new", "null", "num", "operator", "part", "required", "rethrow",
    "return", "sealed", "static", "super", "switch", "this", "throw", "true", "try", "typedef",
    "var", "void", "while", "with", "yield",
];

#[rustfmt::skip]
const PHP_KEYWORDS: &[&str] = &[
    "abstract", "and", "array", "as", "break", "callable", "case", "catch", "class", "clone",
    "const", "continue", "declare", "default", "die", "do", "echo", "else", "elseif", "empty",
    "enddeclare", "endfor", "endforeach", "endif", "endswitch", "endwhile", "enum", "eval",
    "exit", "extends", "false", "final", "finally", "fn", "for", "foreach", "function",
    "global", "goto", "if", "implements", "include", "include_once", "instanceof", "insteadof",
    "interface", "isset", "list", "match", "namespace", "new", "null", "or", "print", "private",
    "protected", "public", "readonly", "require", "require_once", "return", "static", "switch",
    "throw", "trait", "true", "try", "unset", "use", "var", "while", "xor", "yield", "self",
    "parent", "int", "float", "bool", "string", "iterable", "mixed", "never", "void", "object",
];

#[rustfmt::skip]
const CSS_KEYWORDS: &[&str] = &[
    "inherit", "initial", "unset", "revert", "none", "auto", "and", "or", "not", "only", "from",
    "to", "true", "false", "null",
];

#[rustfmt::skip]
const SQL_KEYWORDS: &[&str] = &[
    "language",
    "add", "all", "alter", "analyze", "and", "any", "as", "asc", "auto_increment", "begin",
    "between", "bigint", "blob", "bool", "boolean", "by", "cascade", "case", "cast", "char",
    "charset", "check", "collate", "column", "commit", "conflict", "constraint", "create",
    "cross", "current", "database", "date", "datetime", "decimal", "declare", "default",
    "delete", "desc", "distinct", "do", "double", "drop", "each", "else", "end", "engine",
    "except", "exists", "explain", "false", "fetch", "first", "float", "following", "for",
    "foreign", "from", "full", "function", "grant", "group", "having", "if", "in", "index",
    "inner", "insert", "int", "integer", "intersect", "interval", "into", "is", "join", "json",
    "jsonb", "key", "left", "like", "limit", "loop", "materialized", "modify", "next", "not",
    "nothing", "null", "numeric", "offset", "on", "only", "or", "order", "outer", "over",
    "partition", "preceding", "primary", "procedure", "range", "real", "recursive",
    "references", "rename", "replace", "restrict", "return", "returning", "returns", "revoke",
    "right", "rollback", "row", "rows", "schema", "select", "serial", "set", "smallint", "some",
    "table", "temp", "temporary", "text", "then", "time", "timestamp", "tinyint", "to",
    "transaction", "trigger", "true", "truncate", "unbounded", "union", "unique", "unlogged",
    "update", "using", "uuid", "vacuum", "values", "varchar", "view", "when", "where", "while",
    "window", "with",
];

#[rustfmt::skip]
const LUA_KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if",
    "in", "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];

/// Words after which a `/` starts a regular expression instead of dividing.
#[rustfmt::skip]
const REGEX_AFTER: &[&str] = &[
    "return", "typeof", "instanceof", "in", "of", "new", "delete", "void", "throw", "case",
    "do", "else", "yield", "await", "extends",
];

pub static C: ClikeRules = ClikeRules {
    keywords: C_KEYWORDS,
    single: Single::Char,
    preprocessor: true,
    ..ClikeRules::BASE
};

pub static CPP: ClikeRules = ClikeRules {
    keywords: CPP_KEYWORDS,
    single: Single::Char,
    raw: RawStrings::Cpp,
    preprocessor: true,
    ..ClikeRules::BASE
};

pub static RUST: ClikeRules = ClikeRules {
    keywords: RUST_KEYWORDS,
    single: Single::CharOrLifetime,
    nested_comments: true,
    multiline_strings: true,
    raw: RawStrings::Rust,
    hash_attr: true,
    macros: true,
    shebang: true,
    ..ClikeRules::BASE
};

pub static GO: ClikeRules = ClikeRules {
    keywords: GO_KEYWORDS,
    single: Single::Char,
    backtick: Backtick::Raw,
    ..ClikeRules::BASE
};

pub static JAVA: ClikeRules = ClikeRules {
    keywords: JAVA_KEYWORDS,
    single: Single::Char,
    triple: b"\"",
    annotations: true,
    ..ClikeRules::BASE
};

pub static CSHARP: ClikeRules = ClikeRules {
    keywords: CSHARP_KEYWORDS,
    single: Single::Char,
    triple: b"\"",
    triple_raw: true,
    verbatim: true,
    preprocessor: true,
    ..ClikeRules::BASE
};

pub static JAVASCRIPT: ClikeRules = ClikeRules {
    keywords: JS_KEYWORDS,
    word_extra: b"$",
    backtick: Backtick::Template,
    template: true,
    regex: true,
    annotations: true,
    shebang: true,
    ..ClikeRules::BASE
};

/// JavaScript inside an HTML `<script>`, where no line is a `#!` line.
pub static EMBEDDED_JAVASCRIPT: ClikeRules = ClikeRules {
    shebang: false,
    ..JAVASCRIPT
};

pub static TYPESCRIPT: ClikeRules = ClikeRules {
    keywords: TS_KEYWORDS,
    ..JAVASCRIPT
};

pub static KOTLIN: ClikeRules = ClikeRules {
    keywords: KOTLIN_KEYWORDS,
    single: Single::Char,
    backtick: Backtick::Ident,
    nested_comments: true,
    triple: b"\"",
    triple_raw: true,
    annotations: true,
    shebang: true,
    ..ClikeRules::BASE
};

pub static SWIFT: ClikeRules = ClikeRules {
    keywords: SWIFT_KEYWORDS,
    single: Single::None,
    backtick: Backtick::Ident,
    nested_comments: true,
    triple: b"\"",
    raw: RawStrings::Swift,
    annotations: true,
    preprocessor: true,
    shebang: true,
    ..ClikeRules::BASE
};

pub static DART: ClikeRules = ClikeRules {
    keywords: DART_KEYWORDS,
    triple: b"\"'",
    r_prefix: true,
    annotations: true,
    shebang: true,
    ..ClikeRules::BASE
};

pub static PHP: ClikeRules = ClikeRules {
    keywords: PHP_KEYWORDS,
    case_insensitive: true,
    hash_comment: true,
    multiline_strings: true,
    heredoc: true,
    hash_attr: true,
    variables: true,
    php_tags: true,
    shebang: true,
    ..ClikeRules::BASE
};

pub static CSS: ClikeRules = ClikeRules {
    keywords: CSS_KEYWORDS,
    word_extra: b"-",
    slash_comment: false,
    css: Css::Plain,
    ..ClikeRules::BASE
};

pub static SCSS: ClikeRules = ClikeRules {
    slash_comment: true,
    css: Css::Scss,
    ..CSS
};

pub static SQL: ClikeRules = ClikeRules {
    keywords: SQL_KEYWORDS,
    case_insensitive: true,
    slash_comment: false,
    dash_comment: true,
    backtick: Backtick::Ident,
    escapes: false,
    doubled_quote: true,
    dollar_quote: true,
    ..ClikeRules::BASE
};

pub static LUA: ClikeRules = ClikeRules {
    keywords: LUA_KEYWORDS,
    slash_comment: false,
    dash_comment: true,
    block_comment: false,
    lua_long: true,
    shebang: true,
    ..ClikeRules::BASE
};

// ----- the lexer --------------------------------------------------------------

pub(crate) fn lex(rules: &ClikeRules, line: &str, state: LexState, out: &mut Sink<'_>) -> LexState {
    let mut cx = Cx {
        rules,
        bytes: line.as_bytes(),
        out,
        st: state,
    };
    let resumed = match state.carry {
        Carry::Block => cx.block_from(0, 0),
        Carry::String => cx.string_from(0, 0),
        Carry::Heredoc => cx.heredoc_line(),
        _ => Some(0),
    };
    if let Some(at) = resumed {
        if rules.css == Css::No {
            cx.code(at);
        } else {
            cx.css(at);
        }
    }
    cx.st
}

/// How a string body ended on this line.
/// What a construct that may or may not be at the cursor made of the line.
enum Step {
    /// It is not there.
    No,
    /// It ended on this line; code goes on at this index.
    Next(usize),
    /// It used the rest of the line (or stays open).
    End,
}

impl From<Option<usize>> for Step {
    fn from(next: Option<usize>) -> Self {
        next.map_or(Step::End, Step::Next)
    }
}

enum Body {
    /// Closed; the index after the closing delimiter.
    Closed(usize),
    /// An interpolation `${` starts at this index.
    Interpolation(usize),
    /// Not closed on this line; whether the line ended in a backslash.
    Open(bool),
}

struct Cx<'a, 'b> {
    rules: &'a ClikeRules,
    bytes: &'a [u8],
    out: &'a mut Sink<'b>,
    st: LexState,
}

impl Cx<'_, '_> {
    fn push(&mut self, start: usize, end: usize, kind: TokenKind) {
        self.out.push(start, end, kind);
    }

    /// The state after a construct that spans lines has ended: nothing is
    /// open, the interpolation stack, `aux` and the value bit stay.
    fn clear(&mut self) {
        self.st.carry = Carry::None;
        self.st.quote = 0;
        self.st.depth = 0;
        self.st.word = Word::default();
        self.st.indent &= F_VALUE;
    }

    fn set_value(&mut self, value: bool) {
        if value {
            self.st.indent |= F_VALUE;
        } else {
            self.st.indent &= !F_VALUE;
        }
    }

    fn value(&self) -> bool {
        self.st.indent & F_VALUE != 0
    }

    fn count(&self) -> usize {
        usize::from(self.st.indent >> COUNT_SHIFT)
    }

    /// Opens a string: the delimiter, flags and count of the state.
    fn open_string(&mut self, quote: u8, flags: u16, count: usize, word: &[u8]) {
        let count = u16::try_from(count.min(MAX_LEVEL)).unwrap_or(0);
        self.st.carry = Carry::String;
        self.st.quote = quote;
        self.st.indent = (self.st.indent & F_VALUE) | (flags & FLAGS_MASK) | (count << COUNT_SHIFT);
        self.st.word = Word::new(word);
    }

    fn word_end(&self, mut at: usize) -> usize {
        let extra = self.rules.word_extra;
        while at < self.bytes.len() && (is_word(self.bytes[at]) || extra.contains(&self.bytes[at]))
        {
            at += 1;
        }
        at
    }

    fn is_word_start(&self, byte: u8) -> bool {
        is_word_start(byte) || (byte != b'-' && self.rules.word_extra.contains(&byte))
    }

    fn is_keyword(&self, word: &[u8]) -> bool {
        if word.len() > 24 {
            return false;
        }
        self.rules.keywords.iter().any(|keyword| {
            if self.rules.case_insensitive {
                keyword.as_bytes().eq_ignore_ascii_case(word)
            } else {
                keyword.as_bytes() == word
            }
        })
    }

    // ----- the interpolation stack ----------------------------------------------

    /// Pushes an open brace (`true` for a `${`); `false` when the stack is full.
    fn stack_push(&mut self, interpolation: bool) -> bool {
        let stack = self.st.braces;
        if stack == 0 {
            self.st.braces = 0b10 | u16::from(interpolation);
        } else if stack & 0x8000 != 0 {
            return false;
        } else {
            self.st.braces = (stack << 1) | u16::from(interpolation);
        }
        true
    }

    fn stack_pop(&mut self) -> Option<bool> {
        let stack = self.st.braces;
        if stack == 0 {
            return None;
        }
        let rest = stack >> 1;
        self.st.braces = if rest == 1 { 0 } else { rest };
        Some(stack & 1 == 1)
    }

    // ----- comments -------------------------------------------------------------

    /// A comment at `at`: `None` when there is none; `Some(next)` when the
    /// comment ends on this line (code goes on at `next`, `None` inside when
    /// it reaches the line's end or stays open).
    fn comment(&mut self, at: usize) -> Step {
        let rules = self.rules;
        let bytes = self.bytes;
        let end = bytes.len();
        let byte = bytes[at];
        let next = bytes.get(at + 1).copied();
        if byte == b'/' && rules.slash_comment && next == Some(b'/') {
            self.push(at, end, TokenKind::Comment);
            return Step::End;
        }
        if byte == b'/' && rules.block_comment && next == Some(b'*') {
            self.st.carry = Carry::Block;
            self.st.depth = 1;
            return self.block_from(at, at + 2).into();
        }
        if byte == b'-' && rules.dash_comment && next == Some(b'-') {
            if rules.lua_long
                && let Some(level) = long_open(bytes, at + 2)
            {
                self.st.carry = Carry::Block;
                self.st.depth = 1;
                self.st.indent =
                    (self.st.indent & F_VALUE) | (u16::try_from(level).unwrap_or(0) << COUNT_SHIFT);
                return self.block_from(at, at + 2 + level + 2).into();
            }
            self.push(at, end, TokenKind::Comment);
            return Step::End;
        }
        if byte == b'#' {
            let hashbang = next == Some(b'!') && bytes.get(at + 2) != Some(&b'[');
            if (rules.shebang && at == 0 && hashbang) || (rules.hash_comment && next != Some(b'['))
            {
                self.push(at, end, TokenKind::Comment);
                return Step::End;
            }
        }
        Step::No
    }

    /// Inside a block comment, from `from`; the comment began at `span_start`
    /// (0 when resumed). `Some(next)` when it closes on this line.
    fn block_from(&mut self, span_start: usize, from: usize) -> Option<usize> {
        let bytes = self.bytes;
        let end = bytes.len();
        if self.rules.lua_long {
            let level = self.count();
            if let Some(after) = long_close(bytes, from, level) {
                self.push(span_start, after, TokenKind::Comment);
                self.clear();
                return Some(after);
            }
            self.push(span_start, end, TokenKind::Comment);
            return None;
        }
        let nested = self.rules.nested_comments;
        let mut depth = self.st.depth.max(1);
        let mut at = from;
        while at + 1 < end {
            if bytes[at] == b'*' && bytes[at + 1] == b'/' {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    self.push(span_start, at, TokenKind::Comment);
                    self.clear();
                    return Some(at);
                }
            } else if nested && bytes[at] == b'/' && bytes[at + 1] == b'*' {
                if depth < MAX_NESTING {
                    depth += 1;
                }
                at += 2;
            } else {
                at += 1;
            }
        }
        self.st.depth = depth;
        self.push(span_start, end, TokenKind::Comment);
        None
    }

    // ----- strings --------------------------------------------------------------

    /// Scans the body of the string the state describes, from `from`.
    fn body(&self, from: usize) -> Body {
        let bytes = self.bytes;
        let len = bytes.len();
        let st = &self.st;
        let flags = st.indent & FLAGS_MASK;
        match st.quote {
            b'[' => long_close(bytes, from, self.count()).map_or(Body::Open(false), Body::Closed),
            b'$' => {
                let tag = st.word.as_bytes();
                let mut at = from;
                while at < len {
                    if bytes[at] == b'$'
                        && bytes[at + 1..].starts_with(tag)
                        && bytes.get(at + 1 + tag.len()) == Some(&b'$')
                    {
                        return Body::Closed(at + tag.len() + 2);
                    }
                    at += 1;
                }
                Body::Open(false)
            }
            quote => {
                let raw = flags & F_RAW != 0;
                let triple = flags & F_TRIPLE != 0;
                let doubled = flags & F_DOUBLED != 0;
                let template = self.rules.template && quote == b'`';
                let hashes = if flags & F_HASHES != 0 {
                    self.count()
                } else {
                    0
                };
                let tag = st.word.as_bytes();
                let mut at = from;
                while at < len {
                    let byte = bytes[at];
                    if flags & F_CPP != 0 {
                        if byte == b')'
                            && bytes[at + 1..].starts_with(tag)
                            && bytes.get(at + 1 + tag.len()) == Some(&b'"')
                        {
                            return Body::Closed(at + tag.len() + 2);
                        }
                        at += 1;
                        continue;
                    }
                    if byte == b'\\' && !raw && self.rules.escapes {
                        if at + 1 >= len {
                            return Body::Open(true);
                        }
                        at += 2;
                        continue;
                    }
                    if template
                        && byte == b'$'
                        && bytes.get(at + 1) == Some(&b'{')
                        && self.st.braces & 0x8000 == 0
                    {
                        return Body::Interpolation(at);
                    }
                    if byte == quote {
                        let mut after = at + 1;
                        if triple {
                            if bytes[at..].starts_with(&[quote, quote, quote]) {
                                after = at + 3;
                            } else {
                                at += 1;
                                continue;
                            }
                        } else if doubled && bytes.get(at + 1) == Some(&quote) {
                            at += 2;
                            continue;
                        }
                        if hashes > 0 {
                            let run = bytes[after..]
                                .iter()
                                .take(hashes)
                                .take_while(|&&byte| byte == b'#')
                                .count();
                            if run < hashes {
                                at += 1;
                                continue;
                            }
                            after += hashes;
                        }
                        return Body::Closed(after);
                    }
                    at += 1;
                }
                Body::Open(false)
            }
        }
    }

    /// Whether an unclosed string goes on over the line break.
    fn continues(&self, escaped: bool) -> bool {
        escaped
            || self.rules.multiline_strings
            || matches!(self.st.quote, b'`' | b'[' | b'$')
            || self.st.indent & (F_RAW | F_TRIPLE | F_DOUBLED | F_CPP) != 0
    }

    /// Lexes the string the state describes from `from`; the string began at
    /// `span_start`. `Some(next)` when code goes on at `next`; `None` when the
    /// line is used up (the carry says whether the string goes on).
    fn string_from(&mut self, span_start: usize, from: usize) -> Option<usize> {
        let end = self.bytes.len();
        match self.body(from) {
            Body::Closed(stop) => {
                self.push(span_start, stop, TokenKind::String);
                self.clear();
                self.set_value(true);
                Some(stop)
            }
            Body::Interpolation(dollar) => {
                self.push(span_start, dollar, TokenKind::String);
                self.push(dollar, dollar + 2, TokenKind::Punctuation);
                self.stack_push(true);
                self.clear();
                self.set_value(false);
                Some(dollar + 2)
            }
            Body::Open(escaped) => {
                self.push(span_start, end, TokenKind::String);
                if self.continues(escaped) {
                    None
                } else {
                    self.clear();
                    self.set_value(true);
                    Some(end)
                }
            }
        }
    }

    /// A string whose quote is at `quote_at`; `span_start` is its prefix.
    fn plain_string(&mut self, span_start: usize, quote_at: usize) -> Option<usize> {
        let quote = self.bytes[quote_at];
        let rules = self.rules;
        let mut flags = 0;
        let mut width = 1;
        if rules.triple.contains(&quote)
            && self.bytes[quote_at..].starts_with(&[quote, quote, quote])
        {
            flags |= F_TRIPLE;
            if rules.triple_raw {
                flags |= F_RAW;
            }
            width = 3;
        }
        if rules.doubled_quote {
            flags |= F_DOUBLED;
        }
        self.open_string(quote, flags, 0, b"");
        self.string_from(span_start, quote_at + width)
    }

    /// A character literal, a lifetime or a lone apostrophe whose quote is at
    /// `quote_at`; returns where code goes on.
    fn char_literal(&mut self, span_start: usize, quote_at: usize) -> usize {
        let bytes = self.bytes;
        let mut close = None;
        match bytes.get(quote_at + 1) {
            None => {}
            Some(b'\\') => {
                let limit = (quote_at + 14).min(bytes.len());
                close = (quote_at + 3..limit).find(|&at| bytes[at] == b'\'');
            }
            Some(_) => {
                let after = next_char(bytes, quote_at + 1);
                if bytes.get(after) == Some(&b'\'') {
                    close = Some(after);
                }
            }
        }
        if close.is_none()
            && self.rules.single == Single::Char
            && bytes.get(quote_at + 1).is_some_and(|&byte| byte != b'\\')
        {
            // A constant of several characters (`'ab'`).
            let limit = (quote_at + 9).min(bytes.len());
            close = (quote_at + 2..limit).find(|&at| bytes[at] == b'\'');
        }
        if let Some(close) = close {
            self.push(span_start, close + 1, TokenKind::String);
            self.set_value(true);
            return close + 1;
        }
        if self.rules.single == Single::CharOrLifetime
            && bytes
                .get(quote_at + 1)
                .is_some_and(|&byte| is_word_start(byte))
        {
            let stop = self.word_end(quote_at + 1);
            self.push(quote_at, stop, TokenKind::Tag);
            self.set_value(false);
            return stop;
        }
        self.push(quote_at, quote_at + 1, TokenKind::Punctuation);
        self.set_value(false);
        quote_at + 1
    }

    /// A word directly followed by a quote may be a string prefix (`r#"`,
    /// `b"`, `R"x(`, `L'`). `None` when it is not one.
    fn string_prefix(&mut self, start: usize, stop: usize) -> Step {
        let rules = self.rules;
        let bytes = self.bytes;
        let Some(&quote) = bytes.get(stop) else {
            return Step::No;
        };
        let word = &bytes[start..stop];
        if word.len() > 3 {
            return Step::No;
        }
        match rules.raw {
            RawStrings::Rust => {
                if matches!(word, b"r" | b"br" | b"cr") && matches!(quote, b'#' | b'"') {
                    let mut at = stop;
                    while bytes.get(at) == Some(&b'#') && at - stop <= MAX_LEVEL {
                        at += 1;
                    }
                    if bytes.get(at) == Some(&b'"') && at - stop <= MAX_LEVEL {
                        self.open_string(b'"', F_RAW | F_HASHES, at - stop, b"");
                        return self.string_from(start, at + 1).into();
                    }
                    return Step::No;
                }
                if matches!(word, b"b" | b"c") && quote == b'"' {
                    return self.plain_string(start, stop).into();
                }
                if word == b"b" && quote == b'\'' {
                    return Step::Next(self.char_literal(start, stop));
                }
            }
            RawStrings::Cpp => {
                if matches!(word, b"R" | b"LR" | b"uR" | b"UR" | b"u8R") && quote == b'"' {
                    let open = stop + 1;
                    let limit = (open + MAX_CPP_DELIM + 1).min(bytes.len());
                    let Some(paren) = (open..limit).find(|&at| {
                        matches!(bytes[at], b'(' | b')' | b'\\' | b'"') || is_ws(bytes[at])
                    }) else {
                        return Step::No;
                    };
                    if bytes[paren] != b'(' {
                        return Step::No;
                    }
                    self.open_string(b'"', F_CPP, 0, &bytes[open..paren]);
                    return self.string_from(start, paren + 1).into();
                }
                if matches!(word, b"L" | b"u" | b"U" | b"u8") {
                    if quote == b'"' {
                        return self.plain_string(start, stop).into();
                    }
                    if quote == b'\'' {
                        return Step::Next(self.char_literal(start, stop));
                    }
                }
            }
            RawStrings::Swift | RawStrings::None => {}
        }
        if rules.r_prefix && matches!(word, b"r" | b"R") && matches!(quote, b'"' | b'\'') {
            let mut flags = F_RAW;
            let mut width = 1;
            if rules.triple.contains(&quote) && bytes[stop..].starts_with(&[quote, quote, quote]) {
                flags |= F_TRIPLE;
                width = 3;
            }
            self.open_string(quote, flags, 0, b"");
            return self.string_from(start, stop + width).into();
        }
        Step::No
    }

    /// A Swift raw string `#"..."#` at `at` (a run of `#` then a quote).
    fn swift_raw(&mut self, at: usize) -> Step {
        let bytes = self.bytes;
        let mut quote_at = at;
        while bytes.get(quote_at) == Some(&b'#') && quote_at - at <= MAX_LEVEL {
            quote_at += 1;
        }
        if bytes.get(quote_at) != Some(&b'"') || quote_at - at > MAX_LEVEL {
            return Step::No;
        }
        let mut flags = F_RAW | F_HASHES;
        let mut width = 1;
        if bytes[quote_at..].starts_with(b"\"\"\"") {
            flags |= F_TRIPLE;
            width = 3;
        }
        self.open_string(b'"', flags, quote_at - at, b"");
        self.string_from(at, quote_at + width).into()
    }

    /// A C# `@"..."`, `$"..."` or `$@"..."` string at `at`.
    fn verbatim_string(&mut self, at: usize) -> Step {
        let bytes = self.bytes;
        let mut quote_at = at;
        let mut verbatim = false;
        while quote_at < at + 3 && matches!(bytes.get(quote_at), Some(b'@' | b'$')) {
            verbatim |= bytes[quote_at] == b'@';
            quote_at += 1;
        }
        if quote_at == at || bytes.get(quote_at) != Some(&b'"') {
            return Step::No;
        }
        if bytes[quote_at..].starts_with(b"\"\"\"") {
            self.open_string(b'"', F_TRIPLE | F_RAW, 0, b"");
            return self.string_from(at, quote_at + 3).into();
        }
        let flags = if verbatim { F_RAW | F_DOUBLED } else { 0 };
        self.open_string(b'"', flags, 0, b"");
        self.string_from(at, quote_at + 1).into()
    }

    /// A Lua long string `[==[ ... ]==]` at `at`.
    fn lua_string(&mut self, at: usize) -> Step {
        let Some(level) = long_open(self.bytes, at) else {
            return Step::No;
        };
        self.open_string(b'[', 0, level, b"");
        self.string_from(at, at + level + 2).into()
    }

    /// A SQL dollar-quoted string `$tag$ ... $tag$` at `at`.
    fn dollar_string(&mut self, at: usize) -> Step {
        let bytes = self.bytes;
        let mut stop = at + 1;
        while stop < bytes.len() && stop - at <= MAX_DOLLAR_TAG + 1 && is_word(bytes[stop]) {
            stop += 1;
        }
        if bytes.get(stop) != Some(&b'$') {
            return Step::No;
        }
        if bytes.get(at + 1).is_some_and(u8::is_ascii_digit) {
            return Step::No;
        }
        self.open_string(b'$', 0, 0, &bytes[at + 1..stop]);
        self.string_from(at, stop + 1).into()
    }

    // ----- PHP here documents ------------------------------------------------------

    /// A line inside a here document: the end line or a body line.
    fn heredoc_line(&mut self) -> Option<usize> {
        let bytes = self.bytes;
        let word = self.st.word;
        let tag = word.as_bytes();
        let start = skip_ws(bytes, 0);
        if bytes[start..].starts_with(tag)
            && !bytes.get(start + tag.len()).is_some_and(|&b| is_word(b))
        {
            let stop = start + tag.len();
            self.push(start, stop, TokenKind::Tag);
            self.clear();
            self.set_value(true);
            return Some(stop);
        }
        self.push(0, bytes.len(), TokenKind::String);
        None
    }

    /// `<<<WORD`, `<<<"WORD"` or `<<<'WORD'` at `at`; the rest of the line is
    /// left alone. `false` when it is not a here document.
    fn heredoc_open(&mut self, at: usize) -> bool {
        let bytes = self.bytes;
        if !bytes[at..].starts_with(b"<<<") {
            return false;
        }
        let mut open = skip_ws(bytes, at + 3);
        let quote = bytes
            .get(open)
            .copied()
            .filter(|b| matches!(b, b'"' | b'\''));
        if quote.is_some() {
            open += 1;
        }
        if !bytes.get(open).is_some_and(|&b| is_word_start(b)) {
            return false;
        }
        let stop = self.word_end(open);
        let mut after = stop;
        if let Some(quote) = quote {
            if bytes.get(stop) != Some(&quote) {
                return false;
            }
            after = stop + 1;
        }
        if stop - open > Word::CAPACITY {
            return false;
        }
        self.push(at, at + 3, TokenKind::Punctuation);
        self.push(skip_ws(bytes, at + 3), after, TokenKind::Tag);
        self.st.carry = Carry::Heredoc;
        self.st.word = Word::new(&bytes[open..stop]);
        true
    }

    // ----- code -------------------------------------------------------------------

    /// The end of a number that starts at `at`.
    fn number_end(&self, at: usize) -> usize {
        let bytes = self.bytes;
        let len = bytes.len();
        let hex = bytes[at] == b'0' && matches!(bytes.get(at + 1), Some(b'x' | b'X'));
        let mut stop = at + 1;
        while stop < len {
            let byte = bytes[stop];
            if byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80 {
                let exponent = if hex {
                    matches!(byte, b'p' | b'P')
                } else {
                    matches!(byte, b'e' | b'E')
                };
                stop += 1;
                if exponent
                    && matches!(bytes.get(stop), Some(b'+' | b'-'))
                    && bytes.get(stop + 1).is_some_and(u8::is_ascii_digit)
                {
                    stop += 1;
                }
            } else if byte == b'.' && bytes.get(stop + 1).is_some_and(u8::is_ascii_digit) {
                stop += 1;
            } else if byte == b'\''
                && self.rules.single == Single::Char
                && bytes[stop - 1].is_ascii_alphanumeric()
                && bytes.get(stop + 1).is_some_and(u8::is_ascii_alphanumeric)
            {
                // A C++ digit separator.
                stop += 1;
            } else if byte == b'%' && self.rules.css != Css::No {
                return stop + 1;
            } else {
                break;
            }
        }
        stop
    }

    /// Whether a `.` or a sign at `at` starts a number (`.5`, not `a.5`).
    fn after_value_byte(&self, at: usize) -> bool {
        at > 0 && {
            let before = self.bytes[at - 1];
            is_word(before) || matches!(before, b')' | b']' | b'.')
        }
    }

    /// Whether a `/` at `at` starts a regular expression; the index after it.
    fn regex_end(&self, at: usize) -> Option<usize> {
        let bytes = self.bytes;
        if self.value() || (at > 0 && bytes[at - 1] == b'<') {
            return None;
        }
        let limit = (at + REGEX_LOOKAHEAD).min(bytes.len());
        let mut index = at + 1;
        let mut class = false;
        while index < limit {
            match bytes[index] {
                b'\\' => index += 1,
                b'[' => class = true,
                b']' => class = false,
                b'/' if !class => {
                    let mut stop = index + 1;
                    while bytes.get(stop).is_some_and(|&b| b.is_ascii_alphabetic()) {
                        stop += 1;
                    }
                    return (index > at + 1).then_some(stop);
                }
                _ => {}
            }
            index += 1;
        }
        None
    }

    /// `#include`, `#define`, ... at `at`; the index after the directive (and
    /// its `<header>`).
    fn directive(&mut self, at: usize) -> Option<usize> {
        let bytes = self.bytes;
        let name = skip_ws(bytes, at + 1);
        let stop = {
            let mut stop = name;
            while stop < bytes.len() && bytes[stop].is_ascii_alphabetic() {
                stop += 1;
            }
            stop
        };
        if stop == name {
            return None;
        }
        self.push(at, stop, TokenKind::Tag);
        let word = &bytes[name..stop];
        if matches!(word, b"include" | b"include_next" | b"import") {
            let open = skip_ws(bytes, stop);
            if bytes.get(open) == Some(&b'<')
                && let Some(close) = (open + 1..(open + LOOKAHEAD).min(bytes.len()))
                    .find(|&index| bytes[index] == b'>')
            {
                self.push(open, close + 1, TokenKind::String);
                return Some(close + 1);
            }
        }
        Some(stop)
    }

    /// A `#[...]` or `#![...]` attribute at `at`; the index after it.
    fn attribute(&mut self, at: usize) -> Option<usize> {
        let bytes = self.bytes;
        let mut open = at + 1;
        if bytes.get(open) == Some(&b'!') {
            open += 1;
        }
        if bytes.get(open) != Some(&b'[') {
            return None;
        }
        let mut depth = 0_u32;
        let mut stop = bytes.len();
        for (index, &byte) in bytes.iter().enumerate().skip(open) {
            match byte {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        stop = index + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        self.push(at, stop, TokenKind::Tag);
        Some(stop)
    }

    /// `<?php`, `<?=`, `<?` or `?>` at `at`; the index after it.
    fn php_tag(&mut self, at: usize) -> Option<usize> {
        let bytes = self.bytes;
        let stop = if bytes[at..].starts_with(b"<?") {
            let rest = &bytes[at + 2..];
            if rest.len() >= 3 && rest[..3].eq_ignore_ascii_case(b"php") {
                at + 5
            } else if rest.first() == Some(&b'=') {
                at + 3
            } else {
                at + 2
            }
        } else if bytes[at..].starts_with(b"?>") {
            at + 2
        } else {
            return None;
        };
        self.push(at, stop, TokenKind::Tag);
        Some(stop)
    }

    /// The main loop over a line of code from `at`.
    fn code(&mut self, mut at: usize) {
        let rules = self.rules;
        let bytes = self.bytes;
        let end = bytes.len();
        let mut first = at == 0;
        while at < end {
            let byte = bytes[at];
            if is_ws(byte) {
                at += 1;
                continue;
            }
            match self.comment(at) {
                Step::Next(next) => {
                    at = next;
                    continue;
                }
                Step::End => return,
                Step::No => {}
            }
            let was_first = first;
            first = false;
            match byte {
                b'"' if rules.double => match self.plain_string(at, at) {
                    Some(next) => at = next,
                    None => return,
                },
                b'\'' if rules.single == Single::String => match self.plain_string(at, at) {
                    Some(next) => at = next,
                    None => return,
                },
                b'\'' if matches!(rules.single, Single::Char | Single::CharOrLifetime) => {
                    at = self.char_literal(at, at);
                }
                b'`' => match rules.backtick {
                    Backtick::Raw | Backtick::Template => {
                        let flags = if rules.backtick == Backtick::Raw {
                            F_RAW
                        } else {
                            0
                        };
                        self.open_string(b'`', flags, 0, b"");
                        match self.string_from(at, at + 1) {
                            Some(next) => at = next,
                            None => return,
                        }
                    }
                    Backtick::Ident => {
                        let stop = bytes[at + 1..]
                            .iter()
                            .position(|&b| b == b'`')
                            .map_or(end, |close| at + 1 + close + 1);
                        self.push(at, stop, TokenKind::Key);
                        self.set_value(true);
                        at = stop;
                    }
                    Backtick::None => at += 1,
                },
                b'@' | b'$' if rules.verbatim => match self.verbatim_string(at) {
                    Step::Next(next) => at = next,
                    Step::End => return,
                    Step::No => at += 1,
                },
                b'[' if rules.lua_long && long_open(bytes, at).is_some() => {
                    match self.lua_string(at) {
                        Step::Next(next) => at = next,
                        _ => return,
                    }
                }
                b'$' if rules.dollar_quote => match self.dollar_string(at) {
                    Step::Next(next) => at = next,
                    Step::End => return,
                    Step::No => {
                        if bytes.get(at + 1).is_some_and(u8::is_ascii_digit) {
                            let stop = self.number_end(at + 1);
                            self.push(at, stop, TokenKind::Number);
                            at = stop;
                        } else {
                            at += 1;
                        }
                    }
                },
                b'$' if rules.variables => {
                    let mut name = at + 1;
                    while bytes.get(name) == Some(&b'$') && name - at <= 16 {
                        name += 1;
                    }
                    if bytes.get(name).is_some_and(|&b| is_word_start(b)) {
                        let stop = self.word_end(name);
                        self.push(at, stop, TokenKind::Tag);
                        self.set_value(true);
                        at = stop;
                    } else {
                        self.push(at, at + 1, TokenKind::Punctuation);
                        at += 1;
                    }
                }
                b'#' => {
                    let raw = if rules.raw == RawStrings::Swift {
                        self.swift_raw(at)
                    } else {
                        Step::No
                    };
                    if let Step::Next(next) = raw {
                        at = next;
                    } else if let Step::End = raw {
                        return;
                    } else if rules.hash_attr
                        && let Some(next) = self.attribute(at)
                    {
                        self.set_value(false);
                        at = next;
                    } else if rules.preprocessor
                        && was_first
                        && let Some(next) = self.directive(at)
                    {
                        self.set_value(false);
                        at = next;
                    } else {
                        at += 1;
                    }
                }
                b'<' if rules.php_tags && bytes[at..].starts_with(b"<?") => {
                    at = self.php_tag(at).unwrap_or(at + 1);
                }
                b'?' if rules.php_tags && bytes.get(at + 1) == Some(&b'>') => {
                    at = self.php_tag(at).unwrap_or(at + 1);
                }
                b'<' if rules.heredoc && self.heredoc_open(at) => return,
                b'@' if rules.annotations
                    && bytes.get(at + 1).is_some_and(|&b| is_word_start(b)) =>
                {
                    let mut stop = self.word_end(at + 1);
                    while bytes.get(stop) == Some(&b'.')
                        && bytes.get(stop + 1).is_some_and(|&b| is_word_start(b))
                    {
                        stop = self.word_end(stop + 1);
                    }
                    self.push(at, stop, TokenKind::Tag);
                    self.set_value(false);
                    at = stop;
                }
                b'0'..=b'9' => {
                    let stop = self.number_end(at);
                    self.push(at, stop, TokenKind::Number);
                    self.set_value(true);
                    at = stop;
                }
                b'.' if bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
                    && !self.after_value_byte(at) =>
                {
                    let stop = self.number_end(at);
                    self.push(at, stop, TokenKind::Number);
                    self.set_value(true);
                    at = stop;
                }
                _ if self.is_word_start(byte) => match self.word(at) {
                    Some(next) => at = next,
                    None => return,
                },
                b'/' if rules.regex => {
                    if let Some(stop) = self.regex_end(at) {
                        self.push(at, stop, TokenKind::String);
                        self.set_value(true);
                        at = stop;
                    } else {
                        self.push(at, at + 1, TokenKind::Punctuation);
                        self.set_value(false);
                        at += 1;
                    }
                }
                b'{' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    if rules.template && self.st.braces != 0 && !self.stack_push(false) {
                        self.st.aux = self.st.aux.saturating_add(1);
                    }
                    self.set_value(false);
                    at += 1;
                }
                b'}' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    at += 1;
                    if rules.template && (self.st.aux > 0 || self.st.braces != 0) {
                        if self.st.aux > 0 {
                            self.st.aux -= 1;
                        } else if self.stack_pop() == Some(true) {
                            self.open_string(b'`', 0, 0, b"");
                            match self.string_from(at, at) {
                                Some(next) => at = next,
                                None => return,
                            }
                            continue;
                        }
                    }
                    self.set_value(true);
                }
                b')' | b']' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    self.set_value(true);
                    at += 1;
                }
                b';' | b',' | b':' | b'?' | b'=' | b'<' | b'>' | b'!' | b'&' | b'|' | b'^'
                | b'~' | b'+' | b'-' | b'*' | b'/' | b'%' | b'(' | b'[' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    self.set_value(false);
                    at += 1;
                }
                _ => at += 1,
            }
        }
    }

    /// A word at `at` (a keyword, a name, a prefixed string, a macro); `None`
    /// when the line is used up.
    fn word(&mut self, at: usize) -> Option<usize> {
        let rules = self.rules;
        let bytes = self.bytes;
        let stop = self.word_end(at);
        if rules.raw != RawStrings::None || rules.r_prefix {
            match self.string_prefix(at, stop) {
                Step::Next(next) => return Some(next),
                Step::End => return None,
                Step::No => {}
            }
        }
        let word = &bytes[at..stop];
        let keyword = self.is_keyword(word);
        if rules.macros
            && !keyword
            && bytes.get(stop) == Some(&b'!')
            && matches!(bytes.get(stop + 1), Some(b'(' | b'[' | b'{'))
        {
            self.push(at, stop + 1, TokenKind::Tag);
            self.set_value(false);
            return Some(stop + 1);
        }
        if keyword {
            self.push(at, stop, TokenKind::Keyword);
            let divides = !rules.regex
                || !REGEX_AFTER
                    .iter()
                    .any(|candidate| candidate.as_bytes() == word);
            self.set_value(divides);
        } else {
            self.set_value(true);
        }
        Some(stop)
    }

    // ----- CSS and SCSS --------------------------------------------------------------

    /// Whether the declaration that has its colon before `from` is one (a
    /// property) and not a selector with a block after it.
    fn is_declaration(&self, from: usize) -> bool {
        let bytes = self.bytes;
        let limit = (from + LOOKAHEAD).min(bytes.len());
        let mut at = from;
        while at < limit {
            match bytes[at] {
                b'{' if at == 0 || bytes[at - 1] != b'#' => return false,
                b';' | b'}' => return true,
                quote @ (b'"' | b'\'') => {
                    at = super::scan::scan_string_body(bytes, at + 1, quote, true).0;
                    continue;
                }
                _ => {}
            }
            at += 1;
        }
        true
    }

    /// The main loop over a line of CSS or SCSS from `at`.
    fn css(&mut self, mut at: usize) {
        let rules = self.rules;
        let bytes = self.bytes;
        let end = bytes.len();
        // At the start of a statement a word followed by a colon is a
        // property; `value` is set between that colon and the end of the
        // declaration, `parens` counts the open parentheses of this line.
        let mut statement = true;
        let mut value = false;
        let mut parens = 0_u32;
        while at < end {
            let byte = bytes[at];
            if is_ws(byte) {
                at += 1;
                continue;
            }
            match self.comment(at) {
                Step::Next(next) => {
                    at = next;
                    continue;
                }
                Step::End => return,
                Step::No => {}
            }
            let start = at;
            let mut keeps_statement = false;
            match byte {
                b'"' | b'\'' => match self.plain_string(at, at) {
                    Some(next) => at = next,
                    None => return,
                },
                b'{' | b'}' | b';' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    if byte == b'{' {
                        self.st.aux = self.st.aux.saturating_add(1);
                    } else if byte == b'}' {
                        self.st.aux = self.st.aux.saturating_sub(1);
                    }
                    value = false;
                    keeps_statement = true;
                    statement = true;
                    at += 1;
                }
                b'(' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    parens += 1;
                    keeps_statement = true;
                    statement = true;
                    at += 1;
                }
                b')' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    parens = parens.saturating_sub(1);
                    at += 1;
                }
                b',' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    keeps_statement = true;
                    statement = parens > 0;
                    at += 1;
                }
                b'@' => {
                    let stop = self.word_end(at + 1);
                    if stop > at + 1 {
                        self.push(at, stop, TokenKind::Keyword);
                        at = stop;
                    } else {
                        at += 1;
                    }
                }
                b'!' => {
                    let stop = self.word_end(at + 1);
                    if stop > at + 1 {
                        self.push(at, stop, TokenKind::Keyword);
                        at = stop;
                    } else {
                        self.push(at, at + 1, TokenKind::Punctuation);
                        at += 1;
                    }
                }
                b'#' => {
                    at = self.css_hash(at, value || parens > 0 || (self.st.aux > 0 && !statement));
                }
                b'.' if bytes.get(at + 1).is_some_and(u8::is_ascii_digit) => {
                    let stop = self.number_end(at);
                    self.push(at, stop, TokenKind::Number);
                    at = stop;
                }
                b'.' if bytes.get(at + 1).is_some_and(|&b| {
                    self.is_word_start(b) || b == b'-' || (b == b'#' && rules.css == Css::Scss)
                }) =>
                {
                    // A class; `.#{$name}-x` too; `math.div(` is a call.
                    let mut stop = at + 1;
                    if bytes.get(stop) == Some(&b'#') && bytes.get(stop + 1) == Some(&b'{') {
                        let limit = (stop + LOOKAHEAD).min(end);
                        stop = (stop + 2..limit)
                            .find(|&index| bytes[index] == b'}')
                            .map_or(stop + 1, |close| close + 1);
                    }
                    stop = self.word_end(stop);
                    if bytes.get(stop) != Some(&b'(') {
                        self.push(at, stop, TokenKind::Tag);
                    }
                    at = stop;
                }
                b':' => {
                    let colons = if bytes.get(at + 1) == Some(&b':') {
                        2
                    } else {
                        1
                    };
                    if !value
                        && bytes
                            .get(at + colons)
                            .is_some_and(|&b| self.is_word_start(b))
                    {
                        let stop = self.word_end(at + colons);
                        self.push(at, stop, TokenKind::Tag);
                        at = stop;
                    } else {
                        self.push(at, at + 1, TokenKind::Punctuation);
                        at += 1;
                    }
                }
                b'0'..=b'9' => {
                    let stop = self.number_end(at);
                    self.push(at, stop, TokenKind::Number);
                    at = stop;
                }
                b'-' | b'+'
                    if bytes
                        .get(at + 1)
                        .is_some_and(|&b| b.is_ascii_digit() || b == b'.')
                        && !self.after_value_byte(at)
                        && (value || parens > 0) =>
                {
                    let stop = self.number_end(at + 1);
                    self.push(at, stop, TokenKind::Number);
                    at = stop;
                }
                b'$' if rules.css == Css::Scss => {
                    let stop = self.word_end(at + 1);
                    if stop == at + 1 {
                        at += 1;
                    } else if let Some(colon) = self.css_colon(stop)
                        && (statement || parens > 0)
                    {
                        self.push(at, stop, TokenKind::Key);
                        self.push(colon, colon + 1, TokenKind::Punctuation);
                        value = true;
                        at = colon + 1;
                    } else {
                        self.push(at, stop, TokenKind::Tag);
                        at = stop;
                    }
                }
                _ if is_word_start(byte)
                    || (byte == b'-'
                        && bytes
                            .get(at + 1)
                            .is_some_and(|&b| is_word_start(b) || b == b'-')) =>
                {
                    let stop = self.word_end(at);
                    let word = &bytes[at..stop];
                    let colon = self.css_colon(stop);
                    if let Some(colon) = colon
                        && statement
                        && (self.st.aux > 0 || parens > 0 || word.starts_with(b"--"))
                        && (parens > 0 || self.is_declaration(colon + 1))
                    {
                        self.push(at, stop, TokenKind::Key);
                        self.push(colon, colon + 1, TokenKind::Punctuation);
                        value = true;
                        at = colon + 1;
                    } else if bytes.get(stop) == Some(&b'(') && word.eq_ignore_ascii_case(b"url") {
                        at = self.css_url(stop);
                    } else if word.starts_with(b"--") {
                        self.push(at, stop, TokenKind::Tag);
                        at = stop;
                    } else {
                        if self.is_keyword(word) {
                            self.push(at, stop, TokenKind::Keyword);
                        }
                        at = stop;
                    }
                }
                b'>' | b'+' | b'~' | b'*' | b'=' | b'&' | b'%' | b'/' | b'[' | b']' | b'<'
                | b'|' | b'^' | b'-' => {
                    self.push(at, at + 1, TokenKind::Punctuation);
                    at += 1;
                }
                _ => at += 1,
            }
            if !keeps_statement && at > start {
                statement = false;
            }
        }
    }

    /// The colon after a property name that ends at `stop` (white space
    /// allowed, `::` not).
    fn css_colon(&self, stop: usize) -> Option<usize> {
        let colon = skip_ws(self.bytes, stop);
        (self.bytes.get(colon) == Some(&b':') && self.bytes.get(colon + 1) != Some(&b':'))
            .then_some(colon)
    }

    /// `#abc`, `#id` or `#{...}` at `at`; the index after it.
    fn css_hash(&mut self, at: usize, in_value: bool) -> usize {
        let bytes = self.bytes;
        if bytes.get(at + 1) == Some(&b'{') && self.rules.css == Css::Scss {
            let limit = (at + LOOKAHEAD).min(bytes.len());
            if let Some(close) = (at + 2..limit).find(|&index| bytes[index] == b'}') {
                self.push(at, close + 1, TokenKind::Tag);
                return close + 1;
            }
        }
        let stop = self.word_end(at + 1);
        if stop == at + 1 {
            self.push(at, at + 1, TokenKind::Punctuation);
            return at + 1;
        }
        let digits = &bytes[at + 1..stop];
        let colour = in_value
            && matches!(digits.len(), 3 | 4 | 6 | 8)
            && digits.iter().all(u8::is_ascii_hexdigit);
        self.push(
            at,
            stop,
            if colour {
                TokenKind::Number
            } else {
                TokenKind::Tag
            },
        );
        stop
    }

    /// `url(...)` whose `(` is at `open`; the index after it. An unquoted
    /// address is a string.
    fn css_url(&mut self, open: usize) -> usize {
        let bytes = self.bytes;
        self.push(open, open + 1, TokenKind::Punctuation);
        let start = skip_ws(bytes, open + 1);
        if start >= bytes.len() || matches!(bytes[start], b'"' | b'\'') {
            return open + 1;
        }
        let limit = (start + LOOKAHEAD).min(bytes.len());
        let close = (start..limit).find(|&index| bytes[index] == b')');
        let stop = close.unwrap_or(limit);
        self.push(start, stop, TokenKind::String);
        stop
    }
}

// ----- Lua long brackets ---------------------------------------------------------

/// The level of a Lua long bracket `[==[` at `at` (the number of `=`).
fn long_open(bytes: &[u8], at: usize) -> Option<usize> {
    if bytes.get(at) != Some(&b'[') {
        return None;
    }
    let mut level = 0;
    while bytes.get(at + 1 + level) == Some(&b'=') && level <= MAX_LEVEL {
        level += 1;
    }
    (level <= MAX_LEVEL && bytes.get(at + 1 + level) == Some(&b'[')).then_some(level)
}

/// The index after the closing `]==]` of `level` at or after `from`.
fn long_close(bytes: &[u8], from: usize, level: usize) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == b']' {
            let run = bytes[at + 1..]
                .iter()
                .take(level)
                .take_while(|&&byte| byte == b'=')
                .count();
            if run == level && bytes.get(at + 1 + level) == Some(&b']') {
                return Some(at + level + 2);
            }
        }
        at += 1;
    }
    None
}
