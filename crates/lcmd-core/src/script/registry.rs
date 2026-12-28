//! One description of the script API: the variables each context provides, the
//! functions and the methods of the app's value types.
//!
//! Syntax highlighting and code completion read this registry. Tests keep it in
//! step with the engine registration (`api::register`), the variable lists of the
//! rename module and `docs/SCRIPTING.md`, so a new function or variable cannot be
//! added to one place only.

use crate::n_;

/// Where an expression or script runs, which decides the variables it can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Context {
    /// The entry variables only: custom column templates, filters, colour rules.
    Entry,
    /// A `[=expression]` of a rename mask: the entry variables plus `counter`,
    /// `index` and `original`.
    Mask,
    /// The rename script: the entry variables plus `original`, `name` (the new name so
    /// far), `index` and `count`.
    RenameScript,
    /// A user command script: the panels (`cursor`, `marked`, `files`, `folder`, …)
    /// and the functions of [`USER_FUNCTIONS`]; no entry variables.
    UserCommand,
}

/// The type of a value, as far as the editor needs it to offer methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueType {
    Text,
    Int,
    Bool,
    Time,
    Entry,
    /// An array (of entries in the user command variables).
    List,
    /// The photo, music and video details of Multi-rename.
    Media,
}

impl ValueType {
    /// The type name shown to the user.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Text => "string",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Time => "Time",
            Self::Entry => "Entry",
            Self::List => "array",
            Self::Media => "Media",
        }
    }
}

/// A variable a context provides.
#[derive(Clone, Copy, Debug)]
pub struct Variable {
    pub name: &'static str,
    pub ty: ValueType,
    /// The type as the user reads it (`string or ()`).
    pub detail: &'static str,
    pub doc: &'static str,
    /// Provided by the entry API in every context, or only by the others.
    pub entry: bool,
    pub contexts: &'static [Context],
}

/// A function of the app API (also callable as a method of its first argument when
/// that is a `Time`, a string or a number).
#[derive(Clone, Copy, Debug)]
pub struct Function {
    pub name: &'static str,
    pub signature: &'static str,
    pub doc: &'static str,
}

/// A method of a value type.
#[derive(Clone, Copy, Debug)]
pub struct Method {
    pub owner: ValueType,
    pub name: &'static str,
    pub signature: &'static str,
    pub doc: &'static str,
    /// Registered by the app (`true`) or provided by Rhai itself (`false`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub app: bool,
    /// A property read without parentheses (`file.size`).
    pub getter: bool,
    /// Only in user command scripts (registered on their engine only).
    pub user: bool,
}

impl Method {
    /// Whether the editor offers the method in `context`.
    pub fn in_context(&self, context: Context) -> bool {
        if self.owner == ValueType::Media {
            return matches!(context, Context::Mask | Context::RenameScript);
        }
        !self.user || context == Context::UserCommand
    }
}

use Context::{Mask, RenameScript, UserCommand};

const ENTRY: &[Context] = &[Context::Entry, Mask, RenameScript];
const MASK: &[Context] = &[Mask];
const SCRIPT: &[Context] = &[RenameScript];
const MASK_AND_SCRIPT: &[Context] = &[Mask, RenameScript];
const USER: &[Context] = &[UserCommand];

macro_rules! variable {
    ($name:literal, $ty:ident, $detail:literal, $doc:expr, entry) => {
        Variable {
            name: $name,
            ty: ValueType::$ty,
            detail: $detail,
            doc: $doc,
            entry: true,
            contexts: ENTRY,
        }
    };
    ($name:literal, $ty:ident, $detail:literal, $doc:expr, $contexts:ident) => {
        Variable {
            name: $name,
            ty: ValueType::$ty,
            detail: $detail,
            doc: $doc,
            entry: false,
            contexts: $contexts,
        }
    };
}

/// Every variable, the entry API first.
pub const VARIABLES: &[Variable] = &[
    variable!("name", Text, "string", n_!("File name"), entry),
    variable!(
        "ext",
        Text,
        "string or ()",
        n_!("Extension, as in the Ext column"),
        entry
    ),
    variable!(
        "size",
        Int,
        "int or ()",
        n_!("Size in bytes (() for folders)"),
        entry
    ),
    variable!(
        "modified",
        Time,
        "Time or ()",
        n_!("Modification time"),
        entry
    ),
    variable!("created", Time, "Time or ()", n_!("Creation time"), entry),
    variable!("accessed", Time, "Time or ()", n_!("Access time"), entry),
    variable!(
        "kind",
        Text,
        "string",
        n_!("file, directory, symlink or special"),
        entry
    ),
    variable!(
        "is_dir",
        Bool,
        "bool",
        n_!("A folder or a link to one"),
        entry
    ),
    variable!("is_link", Bool, "bool", n_!("A symbolic link"), entry),
    variable!(
        "hidden",
        Bool,
        "bool",
        n_!("Hidden by the file system"),
        entry
    ),
    variable!(
        "entry",
        Entry,
        "Entry",
        n_!("Any property by key: entry[\"unix.uid\"]"),
        entry
    ),
    variable!("counter", Int, "int", n_!("The step's counter value"), MASK),
    variable!(
        "index",
        Int,
        "int",
        n_!("0-based position of the item"),
        MASK_AND_SCRIPT
    ),
    variable!(
        "original",
        Text,
        "string",
        n_!("The original file name"),
        MASK_AND_SCRIPT
    ),
    variable!("count", Int, "int", n_!("Number of items"), SCRIPT),
    variable!(
        "cursor",
        Entry,
        "Entry or ()",
        n_!("The file under the cursor of the active panel"),
        USER
    ),
    variable!(
        "marked",
        List,
        "array of Entry",
        n_!("The marked files of the active panel"),
        USER
    ),
    variable!(
        "selection",
        List,
        "array of Entry",
        n_!("The marked files, or the file under the cursor"),
        USER
    ),
    variable!(
        "files",
        List,
        "array of Entry",
        n_!("Every file shown in the active panel"),
        USER
    ),
    variable!(
        "folder",
        Text,
        "string",
        n_!("The folder of the active panel"),
        USER
    ),
    variable!(
        "other_cursor",
        Entry,
        "Entry or ()",
        n_!("The file under the cursor of the other panel"),
        USER
    ),
    variable!(
        "other_marked",
        List,
        "array of Entry",
        n_!("The marked files of the other panel"),
        USER
    ),
    variable!(
        "other_files",
        List,
        "array of Entry",
        n_!("Every file shown in the other panel"),
        USER
    ),
    variable!(
        "other_folder",
        Text,
        "string",
        n_!("The folder of the other panel"),
        USER
    ),
    variable!(
        "side",
        Text,
        "string",
        n_!("The active panel: \"left\" or \"right\""),
        USER
    ),
    variable!(
        "media",
        Media,
        "Media",
        n_!("Photo, music and video details of the file"),
        MASK_AND_SCRIPT
    ),
];

macro_rules! function {
    ($name:literal, $signature:literal, $doc:expr) => {
        Function {
            name: $name,
            signature: $signature,
            doc: $doc,
        }
    };
}

/// The functions the app registers.
pub const FUNCTIONS: &[Function] = &[
    function!(
        "fmt_size",
        "fmt_size(bytes) -> string",
        n_!("Size with binary units: 1.43 MiB")
    ),
    function!(
        "fmt_size_iec",
        "fmt_size_iec(bytes) -> string",
        n_!("Binary units: KiB, MiB")
    ),
    function!(
        "fmt_size_si",
        "fmt_size_si(bytes) -> string",
        n_!("Decimal units: kB, MB")
    ),
    function!(
        "octal",
        "octal(n) -> string",
        n_!("Octal digits: octal(mode & 0o7777)")
    ),
    function!(
        "mode_string",
        "mode_string(mode) -> string",
        n_!("ls-style permissions: drwxr-xr-x")
    ),
    function!(
        "attr_string",
        "attr_string(attributes) -> string",
        n_!("Windows attribute letters: RHSDACE")
    ),
    function!(
        "pad_left",
        "pad_left(value, width[, fill]) -> string",
        n_!("Pad on the left to width characters")
    ),
    function!(
        "pad_right",
        "pad_right(value, width[, fill]) -> string",
        n_!("Pad on the right to width characters")
    ),
    function!(
        "text",
        "text(value) -> string",
        n_!("The value as a template shows it")
    ),
    function!(
        "basename",
        "basename(path) -> string",
        n_!("Last part of a path")
    ),
    function!(
        "stem",
        "stem(name) -> string",
        n_!("Name without its extension")
    ),
    function!(
        "format",
        "format(time, pattern) -> string",
        n_!("A time formatted, e.g. \"%Y-%m-%d\"")
    ),
    function!(
        "unix",
        "unix(time) -> int",
        n_!("Seconds since 1970-01-01 00:00 UTC")
    ),
    function!(
        "time",
        "time(seconds) -> Time",
        n_!("The Time that many seconds after 1970")
    ),
];

/// The functions of user command scripts, registered on their engine only (see
/// [`crate::script::user`]); expressions, templates and rename scripts cannot call
/// them.
pub const USER_FUNCTIONS: &[Function] = &[
    function!(
        "navigate",
        "navigate([panel,] folder)",
        n_!("Show a folder in the active panel, or in \"left\", \"right\" or \"other\"")
    ),
    function!(
        "open_tab",
        "open_tab([panel,] folder)",
        n_!("Open a folder in a new tab")
    ),
    function!(
        "mark",
        "mark(files)",
        n_!("Mark files (entries or names) in the active panel")
    ),
    function!(
        "unmark",
        "unmark(files)",
        n_!("Unmark files in the active panel")
    ),
    function!(
        "set_marks",
        "set_marks(files)",
        n_!("Mark exactly these files in the active panel")
    ),
    function!(
        "clear_marks",
        "clear_marks()",
        n_!("Unmark everything in the active panel")
    ),
    function!(
        "set_clipboard",
        "set_clipboard(text)",
        n_!("Put text on the clipboard")
    ),
    function!("message", "message(text)", n_!("Show a message")),
    function!(
        "ask",
        "ask(prompt[, default]) -> string or ()",
        n_!("Ask for a text; () when cancelled")
    ),
    function!(
        "choose",
        "choose(prompt, options) -> string or ()",
        n_!("Ask to pick one of the options; () when cancelled")
    ),
    function!(
        "confirm",
        "confirm(question) -> bool",
        n_!("Ask a yes or no question")
    ),
    function!(
        "copy_files",
        "copy_files(files, folder)",
        n_!("Start copying files to a folder (a copy job)")
    ),
    function!(
        "move_files",
        "move_files(files, folder)",
        n_!("Start moving files to a folder (a move job)")
    ),
    function!(
        "delete_files",
        "delete_files(files)",
        n_!("Move files to the trash, asking as Delete does")
    ),
    function!(
        "delete_permanently",
        "delete_permanently(files)",
        n_!("Delete files permanently, asking as Delete does")
    ),
    function!(
        "run_command",
        "run_command(id)",
        n_!("Run a command by its id, e.g. \"panel.refresh\" or \"user.x\"")
    ),
    function!("refresh", "refresh()", n_!("Reload both panels")),
    function!(
        "start",
        "start(program, arguments)",
        n_!("Start a program and go on at once")
    ),
    function!(
        "run",
        "run(program, arguments[, options]) -> map",
        n_!("Run a program and wait: #{code, stdout, stderr, …}")
    ),
    function!(
        "run_shell",
        "run_shell(program, arguments[, options]) -> map",
        n_!("Like run, through the shell; each argument quoted")
    ),
];

macro_rules! method {
    ($owner:ident, $name:literal, $signature:literal, $doc:expr, $app:literal) => {
        Method {
            owner: ValueType::$owner,
            name: $name,
            signature: $signature,
            doc: $doc,
            app: $app,
            getter: false,
            user: false,
        }
    };
}

/// A value of `media` in Multi-rename (`media.artist`).
macro_rules! media_getter {
    ($name:literal, $signature:literal, $doc:expr) => {
        Method {
            owner: ValueType::Media,
            name: $name,
            signature: $signature,
            doc: $doc,
            app: true,
            getter: true,
            user: false,
        }
    };
}

/// A property of an entry in user command scripts (`file.size`).
macro_rules! entry_getter {
    ($name:literal, $signature:literal, $doc:expr) => {
        Method {
            owner: ValueType::Entry,
            name: $name,
            signature: $signature,
            doc: $doc,
            app: true,
            getter: true,
            user: true,
        }
    };
}

/// The methods offered after a `.`. The `app` ones are registered by the app; the
/// others are Rhai's own and a test checks that the engine has them.
pub const METHODS: &[Method] = &[
    method!(
        Time,
        "format",
        "format(pattern) -> string",
        n_!("The time formatted, e.g. \"%Y-%m-%d\""),
        true
    ),
    method!(
        Time,
        "unix",
        "unix() -> int",
        n_!("Seconds since 1970-01-01 00:00 UTC"),
        true
    ),
    method!(
        Time,
        "to_string",
        "to_string() -> string",
        n_!("YYYY-MM-DD HH:MM:SS"),
        true
    ),
    method!(Text, "len", "len() -> int", n_!("Number of bytes"), false),
    method!(
        Text,
        "is_empty",
        "is_empty() -> bool",
        n_!("True for an empty string"),
        false
    ),
    method!(
        Text,
        "to_upper",
        "to_upper() -> string",
        n_!("Upper case"),
        false
    ),
    method!(
        Text,
        "to_lower",
        "to_lower() -> string",
        n_!("Lower case"),
        false
    ),
    method!(
        Text,
        "trim",
        "trim() -> string",
        n_!("Without surrounding white space (changes the string)"),
        false
    ),
    method!(
        Text,
        "contains",
        "contains(text) -> bool",
        n_!("Whether the text occurs"),
        false
    ),
    method!(
        Text,
        "starts_with",
        "starts_with(text) -> bool",
        n_!("Whether it begins with the text"),
        false
    ),
    method!(
        Text,
        "ends_with",
        "ends_with(text) -> bool",
        n_!("Whether it ends with the text"),
        false
    ),
    method!(
        Text,
        "replace",
        "replace(from, to)",
        n_!("Replace every occurrence (changes the string)"),
        false
    ),
    method!(
        Text,
        "sub_string",
        "sub_string(start, len) -> string",
        n_!("A part of the string"),
        false
    ),
    method!(
        Text,
        "index_of",
        "index_of(text) -> int",
        n_!("Position of the text, -1 when absent"),
        false
    ),
    method!(
        Text,
        "split",
        "split(separator) -> array",
        n_!("Split into an array"),
        false
    ),
    method!(
        Int,
        "to_string",
        "to_string() -> string",
        n_!("Decimal text"),
        false
    ),
    method!(Int, "abs", "abs() -> int", n_!("Absolute value"), false),
    method!(
        Int,
        "to_float",
        "to_float() -> float",
        n_!("As a floating-point number"),
        false
    ),
    method!(
        Bool,
        "to_string",
        "to_string() -> string",
        n_!("true or false"),
        false
    ),
    method!(List, "len", "len() -> int", n_!("Number of items"), false),
    method!(
        List,
        "is_empty",
        "is_empty() -> bool",
        n_!("True for an empty array"),
        false
    ),
    method!(
        List,
        "filter",
        "filter(|item| condition) -> array",
        n_!("The items for which the condition is true"),
        false
    ),
    method!(
        List,
        "map",
        "map(|item| value) -> array",
        n_!("A value for each item"),
        false
    ),
    method!(
        List,
        "push",
        "push(item)",
        n_!("Add an item at the end"),
        false
    ),
    media_getter!(
        "date_taken",
        "date_taken: Date or ()",
        n_!("When the photo was taken")
    ),
    media_getter!(
        "camera_make",
        "camera_make: string or ()",
        n_!("Camera maker")
    ),
    media_getter!(
        "camera_model",
        "camera_model: string or ()",
        n_!("Camera model")
    ),
    media_getter!("width", "width: int or ()", n_!("Width in pixels")),
    media_getter!("height", "height: int or ()", n_!("Height in pixels")),
    media_getter!("artist", "artist: string or ()", n_!("Artist")),
    media_getter!("album", "album: string or ()", n_!("Album")),
    media_getter!("title", "title: string or ()", n_!("Title")),
    media_getter!("track", "track: int or ()", n_!("Track number")),
    media_getter!("disc", "disc: int or ()", n_!("Disc number")),
    media_getter!("year", "year: int or ()", n_!("Year")),
    media_getter!("genre", "genre: string or ()", n_!("Genre")),
    media_getter!(
        "duration",
        "duration: int or ()",
        n_!("Duration in seconds")
    ),
    entry_getter!("name", "name: string", n_!("File name")),
    entry_getter!("path", "path: string", n_!("Full path (or address)")),
    entry_getter!("ext", "ext: string or ()", n_!("Extension")),
    entry_getter!("size", "size: int or ()", n_!("Size in bytes")),
    entry_getter!("modified", "modified: Time or ()", n_!("Modification time")),
    entry_getter!("created", "created: Time or ()", n_!("Creation time")),
    entry_getter!("accessed", "accessed: Time or ()", n_!("Access time")),
    entry_getter!(
        "kind",
        "kind: string",
        n_!("file, directory, symlink or special")
    ),
    entry_getter!("is_dir", "is_dir: bool", n_!("A folder or a link to one")),
    entry_getter!("is_link", "is_link: bool", n_!("A symbolic link")),
    entry_getter!("hidden", "hidden: bool", n_!("Hidden by the file system")),
];

/// Names the engine registers that the editor does not offer: `Debug` formatting.
#[cfg_attr(not(test), allow(dead_code))]
pub const UNLISTED: &[&str] = &["to_debug"];

/// Rhai's reserved words and literals.
pub const KEYWORDS: &[&str] = &[
    "let",
    "const",
    "if",
    "else",
    "switch",
    "do",
    "while",
    "until",
    "loop",
    "for",
    "in",
    "break",
    "continue",
    "return",
    "throw",
    "try",
    "catch",
    "fn",
    "private",
    "true",
    "false",
    "this",
    "import",
    "export",
    "as",
    "global",
    "type_of",
    "is_def_var",
    "is_def_fn",
];

/// Whether `word` is a reserved word.
pub fn is_keyword(word: &str) -> bool {
    KEYWORDS.contains(&word)
}

/// The variable `name` as `context` provides it.
pub fn variable(context: Context, name: &str) -> Option<&'static Variable> {
    VARIABLES
        .iter()
        .find(|variable| variable.name == name && variable.contexts.contains(&context))
}

/// Whether `name` is a variable of any context.
pub fn is_variable(name: &str) -> bool {
    VARIABLES.iter().any(|variable| variable.name == name)
}

/// Whether `name` is a function the app registers (in any context).
pub fn is_function(name: &str) -> bool {
    FUNCTIONS
        .iter()
        .chain(USER_FUNCTIONS)
        .any(|function| function.name == name)
}

/// Whether `name` is a method of some type or an app function.
pub fn is_member(name: &str) -> bool {
    METHODS.iter().any(|method| method.name == name) || is_function(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::property::is_standard;
    use crate::rename::{MASK_VARIABLES, SCRIPT_VARIABLES};
    use crate::script::{ENTRY_VARIABLES, ScriptEngine};

    fn in_context(context: Context) -> Vec<&'static str> {
        let mut names: Vec<_> = VARIABLES
            .iter()
            .filter(|variable| variable.contexts.contains(&context))
            .map(|variable| variable.name)
            .collect();
        names.sort_unstable();
        names
    }

    fn sorted(lists: &[&[&'static str]]) -> Vec<&'static str> {
        let mut names: Vec<_> = lists.iter().flat_map(|list| list.iter().copied()).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    #[test]
    fn variables_match_the_contexts() {
        assert_eq!(
            in_context(Context::Entry),
            sorted(&[ENTRY_VARIABLES]),
            "entry variables"
        );
        assert_eq!(
            in_context(Context::Mask),
            sorted(&[ENTRY_VARIABLES, MASK_VARIABLES]),
            "mask variables"
        );
        assert_eq!(
            in_context(Context::RenameScript),
            sorted(&[ENTRY_VARIABLES, SCRIPT_VARIABLES]),
            "script variables"
        );
        assert_eq!(
            in_context(Context::UserCommand),
            sorted(&[crate::script::user::VARIABLES]),
            "user command variables"
        );
        for variable in VARIABLES {
            assert_eq!(
                variable.entry,
                ENTRY_VARIABLES.contains(&variable.name),
                "{}",
                variable.name
            );
            if variable.entry && variable.name != "entry" {
                assert!(
                    is_standard(variable.name) || ["is_dir", "is_link"].contains(&variable.name),
                    "{}",
                    variable.name
                );
            }
        }
    }

    /// The names `api::register` registers (functions and methods; no operators).
    fn registered() -> Vec<String> {
        let mut engine = rhai::Engine::new_raw();
        let formatter: std::sync::Arc<dyn crate::script::TimeFormatter> =
            std::sync::Arc::new(crate::script::Utc);
        let mut names: Vec<String> = crate::script::api::register(&mut engine, &formatter, None)
            .into_iter()
            .filter(|name| name.chars().all(|ch| ch.is_alphanumeric() || ch == '_'))
            .map(str::to_owned)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    #[test]
    fn registry_and_engine_registration_agree() {
        let registered = registered();
        let mut described: Vec<String> = FUNCTIONS
            .iter()
            .map(|function| function.name)
            .chain(
                METHODS
                    .iter()
                    .filter(|method| method.app && !method.user)
                    .map(|method| method.name),
            )
            .chain(UNLISTED.iter().copied())
            .map(str::to_owned)
            .collect();
        described.sort_unstable();
        described.dedup();
        assert_eq!(
            registered, described,
            "left: registered by api::register, right: described in the registry"
        );
    }

    #[test]
    fn user_command_registry_and_engine_registration_agree() {
        let mut registered: Vec<String> = crate::script::user::registered_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        registered.sort_unstable();
        registered.dedup();
        let mut described: Vec<String> = USER_FUNCTIONS
            .iter()
            .map(|function| function.name)
            .chain(
                METHODS
                    .iter()
                    .filter(|method| method.user)
                    .map(|method| method.name),
            )
            .map(str::to_owned)
            .collect();
        described.sort_unstable();
        described.dedup();
        assert_eq!(
            registered, described,
            "left: registered for user command scripts, right: described in the registry"
        );
        for method in METHODS.iter().filter(|method| method.user) {
            assert!(method.app && method.getter, "{}", method.name);
        }
        for function in USER_FUNCTIONS {
            assert!(
                function.signature.starts_with(function.name),
                "{}",
                function.name
            );
            assert!(
                !FUNCTIONS.iter().any(|other| other.name == function.name),
                "{} is also a function of every script",
                function.name
            );
        }
    }

    /// A call of every method Rhai provides that the engine must accept.
    const PROBES: &[(ValueType, &str, &str)] = &[
        (ValueType::Text, "len", "\"abc\".len()"),
        (ValueType::Text, "is_empty", "\"abc\".is_empty()"),
        (ValueType::Text, "to_upper", "\"abc\".to_upper()"),
        (ValueType::Text, "to_lower", "\"abc\".to_lower()"),
        (ValueType::Text, "trim", "let s = \" a \"; s.trim(); s"),
        (ValueType::Text, "contains", "\"abc\".contains(\"b\")"),
        (ValueType::Text, "starts_with", "\"abc\".starts_with(\"a\")"),
        (ValueType::Text, "ends_with", "\"abc\".ends_with(\"c\")"),
        (
            ValueType::Text,
            "replace",
            "let s = \"abc\"; s.replace(\"a\", \"b\"); s",
        ),
        (ValueType::Text, "sub_string", "\"abc\".sub_string(1, 1)"),
        (ValueType::Text, "index_of", "\"abc\".index_of(\"b\")"),
        (ValueType::Text, "split", "\"a b\".split(\" \")"),
        (ValueType::Int, "to_string", "5.to_string()"),
        (ValueType::Int, "abs", "(-5).abs()"),
        (ValueType::Int, "to_float", "5.to_float()"),
        (ValueType::Bool, "to_string", "true.to_string()"),
        (ValueType::List, "len", "[1, 2].len()"),
        (ValueType::List, "is_empty", "[].is_empty()"),
        (ValueType::List, "filter", "[1, 2].filter(|x| x > 1)"),
        (ValueType::List, "map", "[1, 2].map(|x| x * 2)"),
        (ValueType::List, "push", "let a = []; a.push(1); a"),
    ];

    #[test]
    fn rhai_methods_exist_in_the_engine() {
        let engine = ScriptEngine::new();
        for method in METHODS.iter().filter(|method| !method.app) {
            let (_, _, probe) = PROBES
                .iter()
                .find(|(owner, name, _)| *owner == method.owner && *name == method.name)
                .unwrap_or_else(|| panic!("no probe for {}", method.name));
            let result = engine.inner.engine.eval::<rhai::Dynamic>(probe);
            assert!(result.is_ok(), "{probe}: {result:?}");
        }
        assert_eq!(
            PROBES.len(),
            METHODS.iter().filter(|method| !method.app).count()
        );
        for function in FUNCTIONS {
            assert!(function.signature.starts_with(function.name));
        }
    }

    #[test]
    fn every_name_is_documented() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/SCRIPTING.md");
        let Ok(docs) = std::fs::read_to_string(path) else {
            return;
        };
        let names = VARIABLES
            .iter()
            .map(|variable| variable.name)
            .chain(FUNCTIONS.iter().map(|function| function.name))
            .chain(USER_FUNCTIONS.iter().map(|function| function.name))
            .chain(
                METHODS
                    .iter()
                    .filter(|method| method.app)
                    .map(|method| method.name),
            );
        for name in names {
            assert!(
                docs.contains(&format!("`{name}")) || docs.contains(&format!("{name}(")),
                "docs/SCRIPTING.md does not mention {name}"
            );
        }
    }

    #[test]
    fn keywords_are_not_api_names() {
        for keyword in KEYWORDS {
            assert!(!is_variable(keyword) && !is_function(keyword), "{keyword}");
        }
    }
}
