//! The languages (formats) the viewer highlights and how a file is matched to
//! one. A language is a row of data: how it is recognised and which family of
//! lexers (with which rules) reads it.

use super::{Family, Highlighter};
use super::{clike, columns, keyvalue, log, prefix, script};
use crate::n_;

/// One format.
#[derive(Debug)]
pub struct Language {
    /// A stable identifier (`"toml"`), never translated.
    pub id: &'static str,
    /// The name shown in the "Syntax" choice (translated where shown).
    pub name: &'static str,
    pub family: Family,
    /// Whole file names, compared without regard to case: `Cargo.lock`.
    pub file_names: &'static [&'static str],
    /// File name prefixes: `.env.` matches `.env.local`.
    pub name_prefixes: &'static [&'static str],
    /// Extensions without the dot, compared without regard to case.
    pub extensions: &'static [&'static str],
    /// Interpreter names of a `#!` line (`python3`, `bash`); a version number
    /// at the end of the name is ignored.
    pub interpreters: &'static [&'static str],
    /// Content types (MIME types) from the platform's database.
    pub content_types: &'static [&'static str],
}

impl PartialEq for Language {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Language {}

impl Language {
    #[must_use]
    pub fn highlighter(&'static self) -> Highlighter {
        Highlighter::new(self)
    }
}

const NONE: &[&str] = &[];

/// Logs known by their whole name. Rotated ones are found by
/// [`log::names`].
const LOG_NAMES: &[&str] = &[
    "syslog",
    "messages",
    "dmesg",
    "journal",
    "maillog",
    "mail.err",
    "mail.warn",
    "mail.info",
    "nohup.out",
    "catalina.out",
];

/// Every language, in the order of the "Syntax" choice.
pub static LANGUAGES: &[Language] = &[
    Language {
        id: "ini",
        name: n_!("INI file"),
        family: Family::KeyValue(&keyvalue::INI),
        file_names: &[
            "setup.cfg",
            "tox.ini",
            "pytest.ini",
            "php.ini",
            "my.cnf",
            ".pylintrc",
        ],
        name_prefixes: NONE,
        extensions: &["ini", "inf", "cfg", "cnf"],
        interpreters: NONE,
        content_types: &["text/x-ini", "application/x-wine-extension-ini"],
    },
    Language {
        id: "properties",
        name: n_!("Java properties"),
        family: Family::KeyValue(&keyvalue::PROPERTIES),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["properties", "props"],
        interpreters: NONE,
        content_types: &["text/x-java-properties", "application/x-java-properties"],
    },
    Language {
        id: "env",
        name: n_!("Environment file (.env)"),
        family: Family::KeyValue(&keyvalue::ENV),
        file_names: &[".env"],
        name_prefixes: &[".env."],
        extensions: &["env"],
        interpreters: NONE,
        content_types: NONE,
    },
    Language {
        id: "gitconfig",
        name: n_!("Git configuration"),
        family: Family::KeyValue(&keyvalue::GITCONFIG),
        file_names: &[".gitconfig", ".gitmodules", "gitconfig"],
        name_prefixes: NONE,
        extensions: &["gitconfig"],
        interpreters: NONE,
        content_types: NONE,
    },
    Language {
        id: "editorconfig",
        name: n_!("EditorConfig"),
        family: Family::KeyValue(&keyvalue::EDITORCONFIG),
        file_names: &[".editorconfig"],
        name_prefixes: NONE,
        extensions: &["editorconfig"],
        interpreters: NONE,
        content_types: &["text/x-editorconfig"],
    },
    Language {
        id: "systemd",
        name: n_!("systemd unit"),
        family: Family::KeyValue(&keyvalue::SYSTEMD),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &[
            "service",
            "socket",
            "timer",
            "mount",
            "automount",
            "target",
            "path",
            "slice",
            "scope",
            "swap",
            "network",
            "netdev",
            "link",
            "nspawn",
        ],
        interpreters: NONE,
        content_types: &["text/x-systemd-unit", "application/x-systemd-unit"],
    },
    Language {
        id: "desktop",
        name: n_!("Desktop entry"),
        family: Family::KeyValue(&keyvalue::DESKTOP),
        file_names: &[".directory"],
        name_prefixes: NONE,
        extensions: &["desktop"],
        interpreters: NONE,
        content_types: &["application/x-desktop"],
    },
    Language {
        id: "registry",
        name: n_!("Windows registry file"),
        family: Family::KeyValue(&keyvalue::REGISTRY),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["reg"],
        interpreters: NONE,
        content_types: &["text/x-ms-regedit"],
    },
    Language {
        id: "toml",
        name: n_!("TOML"),
        family: Family::Toml,
        file_names: &[
            "Cargo.lock",
            "Pipfile",
            "poetry.lock",
            "uv.lock",
            "pdm.lock",
            "Gopkg.lock",
            "rust-toolchain",
        ],
        name_prefixes: NONE,
        extensions: &["toml"],
        interpreters: NONE,
        content_types: &["application/toml", "text/x-toml"],
    },
    Language {
        id: "json",
        name: n_!("JSON"),
        family: Family::Json { comments: false },
        file_names: &[".babelrc", "composer.lock", "flake.lock", "Pipfile.lock"],
        name_prefixes: NONE,
        extensions: &["json", "geojson", "webmanifest", "ipynb", "har"],
        interpreters: NONE,
        content_types: &["application/json", "application/geo+json"],
    },
    Language {
        id: "jsonl",
        name: n_!("JSON lines"),
        family: Family::JsonLines,
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["jsonl", "ndjson"],
        interpreters: NONE,
        content_types: &["application/x-ndjson", "application/jsonl"],
    },
    Language {
        id: "jsonc",
        name: n_!("JSON with comments"),
        family: Family::Json { comments: true },
        file_names: &[
            "settings.json",
            "tsconfig.json",
            "jsconfig.json",
            "launch.json",
            "tasks.json",
            "keybindings.json",
            "extensions.json",
            "devcontainer.json",
            ".eslintrc.json",
            ".eslintrc",
            ".swcrc",
        ],
        name_prefixes: NONE,
        extensions: &["jsonc", "json5", "code-workspace"],
        interpreters: NONE,
        content_types: &["application/jsonc", "application/json5"],
    },
    Language {
        id: "yaml",
        name: n_!("YAML"),
        family: Family::Yaml,
        file_names: &[".clang-format", ".clang-tidy", ".yamllint", "Chart.lock"],
        name_prefixes: NONE,
        extensions: &["yaml", "yml"],
        interpreters: NONE,
        content_types: &[
            "application/yaml",
            "application/x-yaml",
            "text/yaml",
            "text/x-yaml",
        ],
    },
    Language {
        id: "diff",
        name: n_!("Diff and patch"),
        family: Family::Diff,
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["diff", "patch", "rej"],
        interpreters: NONE,
        content_types: &["text/x-diff", "text/x-patch"],
    },
    Language {
        id: "log",
        name: n_!("Log file"),
        family: Family::Log,
        file_names: LOG_NAMES,
        name_prefixes: NONE,
        extensions: &["log", "err"],
        interpreters: NONE,
        content_types: &["text/x-log"],
    },
    // ----- scripts -------------------------------------------------------------
    Language {
        id: "shell",
        name: n_!("Shell script"),
        family: Family::Script(&script::SHELL),
        file_names: &[
            ".bashrc",
            ".bash_profile",
            ".bash_aliases",
            ".bash_logout",
            ".bash_history",
            ".zshrc",
            ".zshenv",
            ".zprofile",
            ".zlogin",
            ".profile",
            ".xinitrc",
            ".xprofile",
            ".xsession",
            ".envrc",
            "PKGBUILD",
            "APKBUILD",
            "rc.local",
            "bashrc",
            "zshrc",
            "profile",
            "configure",
        ],
        name_prefixes: &["PKGBUILD.", ".bashrc."],
        extensions: &[
            "sh", "bash", "zsh", "ksh", "fish", "ebuild", "install", "command",
        ],
        interpreters: &[
            "sh", "bash", "zsh", "ksh", "dash", "ash", "fish", "mksh", "busybox",
        ],
        content_types: &["application/x-shellscript", "text/x-shellscript"],
    },
    Language {
        id: "python",
        name: n_!("Python"),
        family: Family::Script(&script::PYTHON),
        file_names: &["SConstruct", "SConscript", "wscript", "Snakefile"],
        name_prefixes: NONE,
        extensions: &["py", "pyw", "pyi", "pyx", "gyp", "gypi", "bzl", "star"],
        interpreters: &["python", "python2", "python3", "pypy", "pypy3"],
        content_types: &[
            "text/x-python",
            "text/x-python3",
            "application/x-python",
            "application/x-python-code",
        ],
    },
    Language {
        id: "ruby",
        name: n_!("Ruby"),
        family: Family::Script(&script::RUBY),
        file_names: &[
            "Gemfile",
            "Rakefile",
            "Vagrantfile",
            "Podfile",
            "Brewfile",
            "Guardfile",
            "Capfile",
            "Berksfile",
            "Fastfile",
        ],
        name_prefixes: NONE,
        extensions: &["rb", "rake", "gemspec", "ru", "podspec", "rbw", "jbuilder"],
        interpreters: &["ruby", "jruby", "rake"],
        content_types: &["application/x-ruby", "text/x-ruby"],
    },
    Language {
        id: "perl",
        name: n_!("Perl"),
        family: Family::Script(&script::PERL),
        file_names: &["cpanfile", "Makefile.PL", "Build.PL"],
        name_prefixes: NONE,
        extensions: &["pl", "pm", "t", "pod", "psgi"],
        interpreters: &["perl", "perl5"],
        content_types: &["application/x-perl", "text/x-perl"],
    },
    Language {
        id: "powershell",
        name: n_!("PowerShell"),
        family: Family::Script(&script::POWERSHELL),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["ps1", "psm1", "psd1", "ps1xml"],
        interpreters: &["pwsh", "powershell"],
        content_types: &["application/x-powershell", "text/x-powershell"],
    },
    Language {
        id: "makefile",
        name: n_!("Makefile"),
        family: Family::Script(&script::MAKEFILE),
        file_names: &["Makefile", "makefile", "GNUmakefile", "BSDmakefile"],
        name_prefixes: &["Makefile.", "GNUmakefile."],
        extensions: &["mk", "mak", "make"],
        interpreters: &["make", "gmake"],
        content_types: &["text/x-makefile"],
    },
    Language {
        id: "dockerfile",
        name: n_!("Dockerfile"),
        family: Family::Script(&script::DOCKERFILE),
        file_names: &["Dockerfile", "Containerfile"],
        name_prefixes: &["Dockerfile.", "Containerfile."],
        extensions: &["dockerfile", "containerfile"],
        interpreters: NONE,
        content_types: &["text/x-dockerfile", "application/x-dockerfile"],
    },
    Language {
        id: "nix",
        name: n_!("Nix"),
        family: Family::Script(&script::NIX),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["nix"],
        interpreters: &["nix-shell"],
        content_types: &["text/x-nix", "application/x-nix"],
    },
    Language {
        id: "hcl",
        name: n_!("HCL and Terraform"),
        family: Family::Script(&script::HCL),
        file_names: &[".terraformrc", "terraform.rc"],
        name_prefixes: NONE,
        extensions: &["tf", "tfvars", "hcl", "nomad", "tftpl"],
        interpreters: NONE,
        content_types: &["application/x-hcl", "text/x-hcl", "text/x-terraform"],
    },
    Language {
        id: "r",
        name: n_!("R"),
        family: Family::Script(&script::R),
        file_names: &[".Rprofile", "Rprofile", ".Renviron"],
        name_prefixes: NONE,
        extensions: &["r", "rprofile"],
        interpreters: &["Rscript", "R"],
        content_types: &["text/x-r", "text/x-rsrc", "application/x-r"],
    },
    // ----- C-like languages ----------------------------------------------------
    Language {
        id: "c",
        name: n_!("C"),
        family: Family::Clike(&clike::C),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["c", "h"],
        interpreters: NONE,
        content_types: &["text/x-csrc", "text/x-chdr", "text/x-c"],
    },
    Language {
        id: "cpp",
        name: n_!("C++"),
        family: Family::Clike(&clike::CPP),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &[
            "cc", "cpp", "cxx", "c++", "hpp", "hxx", "hh", "h++", "ipp", "tpp", "inl", "cu", "cuh",
            "ino", "ixx",
        ],
        interpreters: NONE,
        content_types: &["text/x-c++src", "text/x-c++hdr", "text/x-c++", "text/x-cpp"],
    },
    Language {
        id: "rust",
        name: n_!("Rust"),
        family: Family::Clike(&clike::RUST),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["rs"],
        interpreters: NONE,
        content_types: &["text/rust", "text/x-rust"],
    },
    Language {
        id: "go",
        name: n_!("Go"),
        family: Family::Clike(&clike::GO),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["go"],
        interpreters: NONE,
        content_types: &["text/x-go"],
    },
    Language {
        id: "java",
        name: n_!("Java"),
        family: Family::Clike(&clike::JAVA),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["java", "jav"],
        interpreters: NONE,
        content_types: &["text/x-java", "text/x-java-source"],
    },
    Language {
        id: "csharp",
        name: n_!("C#"),
        family: Family::Clike(&clike::CSHARP),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["cs", "csx"],
        interpreters: NONE,
        content_types: &["text/x-csharp"],
    },
    Language {
        id: "javascript",
        name: n_!("JavaScript"),
        family: Family::Clike(&clike::JAVASCRIPT),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["js", "mjs", "cjs", "jsx", "es6", "jsm"],
        interpreters: &["node", "nodejs", "deno", "bun"],
        content_types: &[
            "text/javascript",
            "application/javascript",
            "application/x-javascript",
            "text/jsx",
        ],
    },
    Language {
        id: "typescript",
        name: n_!("TypeScript"),
        family: Family::Clike(&clike::TYPESCRIPT),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["ts", "tsx", "mts", "cts"],
        interpreters: &["ts-node", "tsx"],
        content_types: &[
            "text/typescript",
            "application/typescript",
            "text/x-typescript",
            "text/tsx",
        ],
    },
    Language {
        id: "kotlin",
        name: n_!("Kotlin"),
        family: Family::Clike(&clike::KOTLIN),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["kt", "kts", "ktm"],
        interpreters: &["kotlin"],
        content_types: &["text/x-kotlin"],
    },
    Language {
        id: "swift",
        name: n_!("Swift"),
        family: Family::Clike(&clike::SWIFT),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["swift"],
        interpreters: &["swift"],
        content_types: &["text/x-swift"],
    },
    Language {
        id: "dart",
        name: n_!("Dart"),
        family: Family::Clike(&clike::DART),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["dart"],
        interpreters: &["dart"],
        content_types: &["text/x-dart", "application/vnd.dart"],
    },
    Language {
        id: "php",
        name: n_!("PHP"),
        family: Family::Clike(&clike::PHP),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &[
            "php", "php3", "php4", "php5", "php7", "php8", "phtml", "phps",
        ],
        interpreters: &["php", "php-cgi"],
        content_types: &["application/x-php", "text/x-php", "application/x-httpd-php"],
    },
    Language {
        id: "css",
        name: n_!("CSS"),
        family: Family::Clike(&clike::CSS),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["css"],
        interpreters: NONE,
        content_types: &["text/css"],
    },
    Language {
        id: "scss",
        name: n_!("SCSS"),
        family: Family::Clike(&clike::SCSS),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["scss"],
        interpreters: NONE,
        content_types: &["text/x-scss"],
    },
    Language {
        id: "sql",
        name: n_!("SQL"),
        family: Family::Clike(&clike::SQL),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["sql", "ddl", "psql", "pgsql", "mysql"],
        interpreters: NONE,
        content_types: &["application/sql", "text/x-sql"],
    },
    Language {
        id: "lua",
        name: n_!("Lua"),
        family: Family::Clike(&clike::LUA),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["lua", "luau"],
        interpreters: &["lua", "lua5", "luajit"],
        content_types: &["text/x-lua", "application/x-lua"],
    },
    // ----- markup --------------------------------------------------------------
    Language {
        id: "xml",
        name: n_!("XML"),
        family: Family::Markup { html: false },
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &[
            "xml",
            "svg",
            "ui",
            "xsd",
            "xsl",
            "xslt",
            "plist",
            "xaml",
            "rss",
            "atom",
            "csproj",
            "vbproj",
            "fsproj",
            "proj",
            "kml",
            "gpx",
            "glade",
            "dtd",
            "wsdl",
            "resx",
            "nuspec",
            "xbel",
            "opml",
            "rdf",
            "owl",
            "mathml",
            "xspf",
            "storyboard",
            "xib",
            "manifest",
            "appdata",
            "metainfo",
            "gresource",
            "svgz-xml",
            "sdf",
            "dae",
            "tmx",
            "xliff",
        ],
        interpreters: NONE,
        content_types: &[
            "application/xml",
            "text/xml",
            "image/svg+xml",
            "application/rss+xml",
            "application/atom+xml",
            "application/x-gtk-builder",
            "application/x-plist",
            "application/xslt+xml",
            "application/vnd.google-earth.kml+xml",
            "application/gpx+xml",
        ],
    },
    Language {
        id: "html",
        name: n_!("HTML"),
        family: Family::Markup { html: true },
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["html", "htm", "xhtml", "shtml", "html5", "mht"],
        interpreters: NONE,
        content_types: &["text/html", "application/xhtml+xml"],
    },
    Language {
        id: "markdown",
        name: n_!("Markdown"),
        family: Family::Markdown,
        file_names: &["README", "CONTRIBUTING", "CHANGELOG", "LICENSE.md"],
        name_prefixes: NONE,
        extensions: &[
            "md", "markdown", "mkd", "mdown", "mkdn", "mdx", "rmd", "qmd",
        ],
        interpreters: NONE,
        content_types: &["text/markdown", "text/x-markdown"],
    },
    // ----- columns -------------------------------------------------------------
    Language {
        id: "csv",
        name: n_!("CSV"),
        family: Family::Columns(&columns::CSV),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["csv"],
        interpreters: NONE,
        content_types: &["text/csv", "application/csv"],
    },
    Language {
        id: "tsv",
        name: n_!("TSV"),
        family: Family::Columns(&columns::TSV),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["tsv", "tab"],
        interpreters: NONE,
        content_types: &["text/tab-separated-values"],
    },
    Language {
        id: "fstab",
        name: n_!("fstab"),
        family: Family::Columns(&columns::FSTAB),
        file_names: &["fstab", "mtab"],
        name_prefixes: NONE,
        extensions: NONE,
        interpreters: NONE,
        content_types: NONE,
    },
    Language {
        id: "crontab",
        name: n_!("crontab"),
        family: Family::Columns(&columns::CRONTAB),
        file_names: &["crontab"],
        name_prefixes: &["crontab."],
        extensions: &["crontab"],
        interpreters: NONE,
        content_types: NONE,
    },
    Language {
        id: "hosts",
        name: n_!("hosts file"),
        family: Family::Columns(&columns::HOSTS),
        file_names: &["hosts"],
        name_prefixes: NONE,
        extensions: NONE,
        interpreters: NONE,
        content_types: NONE,
    },
    Language {
        id: "passwd",
        name: n_!("passwd file"),
        family: Family::Columns(&columns::PASSWD),
        file_names: &["passwd", "passwd-"],
        name_prefixes: NONE,
        extensions: NONE,
        interpreters: NONE,
        content_types: NONE,
    },
    Language {
        id: "group",
        name: n_!("group file"),
        family: Family::Columns(&columns::GROUP),
        file_names: &["group", "group-"],
        name_prefixes: NONE,
        extensions: NONE,
        interpreters: NONE,
        content_types: NONE,
    },
    // ----- line prefix ---------------------------------------------------------
    Language {
        id: "po",
        name: n_!("Gettext catalog"),
        family: Family::Prefix(&prefix::PO),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["po", "pot"],
        interpreters: NONE,
        content_types: &[
            "text/x-gettext-translation",
            "text/x-gettext-translation-template",
        ],
    },
    Language {
        id: "cue",
        name: n_!("CUE sheet"),
        family: Family::Prefix(&prefix::CUE),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["cue"],
        interpreters: NONE,
        content_types: &["application/x-cue"],
    },
    Language {
        id: "srt",
        name: n_!("SRT subtitles"),
        family: Family::Prefix(&prefix::SUBTITLES),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["srt"],
        interpreters: NONE,
        content_types: &["application/x-subrip", "text/x-srt"],
    },
    Language {
        id: "vtt",
        name: n_!("WebVTT subtitles"),
        family: Family::Prefix(&prefix::SUBTITLES),
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["vtt"],
        interpreters: NONE,
        content_types: &["text/vtt"],
    },
    Language {
        id: "bat",
        name: n_!("Windows batch file"),
        family: Family::Bat,
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["bat", "cmd"],
        interpreters: NONE,
        content_types: &[
            "application/x-bat",
            "application/x-msdos-program",
            "text/x-msdos-batch",
        ],
    },
    // ----- mail ----------------------------------------------------------------
    // Files of a Maildir have no extension: the viewer tells them by the rule
    // that opens them like folders. No content type: other texts that start
    // like a message are not taken for one.
    Language {
        id: "email",
        name: n_!("E-mail message"),
        family: Family::Mail,
        file_names: NONE,
        name_prefixes: NONE,
        extensions: &["eml"],
        interpreters: NONE,
        content_types: NONE,
    },
    Language {
        id: "sieve",
        name: n_!("Sieve mail filter"),
        family: Family::Sieve,
        file_names: &[".dovecot.sieve"],
        name_prefixes: NONE,
        extensions: &["sieve", "siv"],
        interpreters: NONE,
        content_types: &["application/sieve"],
    },
];

/// All languages.
#[must_use]
pub fn languages() -> &'static [Language] {
    LANGUAGES
}

/// The language with this identifier.
#[must_use]
pub fn language_by_id(id: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|language| language.id == id)
}

/// Finds the language of a file among all of them (see [`detect_in`]).
#[must_use]
pub fn detect(
    file_name: &str,
    first_line: &str,
    content_type: Option<&str>,
) -> Option<&'static Language> {
    detect_in(LANGUAGES, file_name, first_line, content_type)
}

/// Finds the language of a file in `languages`, in this order: the file name
/// (whole name, prefix, then extension, also after a backup or rotation
/// suffix such as `.bak` or `.1`), the `#!` line, the names of rotated logs
/// (`file_name` may be a whole path, for `/var/log`), the content type, and
/// for a file without an extension a first line that only a log has.
#[must_use]
pub fn detect_in<'a>(
    languages: &'a [Language],
    file_name: &str,
    first_line: &str,
    content_type: Option<&str>,
) -> Option<&'a Language> {
    by_name(languages, file_name)
        .or_else(|| {
            let interpreter = interpreter(first_line)?;
            languages.iter().find(|language| {
                language
                    .interpreters
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(interpreter))
            })
        })
        .or_else(|| {
            log::names::by_name(file_name, LOG_NAMES)
                .then(|| languages.iter().find(|language| language.id == "log"))
                .flatten()
        })
        .or_else(|| {
            let content_type = content_type?.split(';').next()?.trim();
            languages.iter().find(|language| {
                language
                    .content_types
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(content_type))
            })
        })
        .or_else(|| {
            (log::names::may_sniff(file_name) && log::names::first_line(first_line))
                .then(|| languages.iter().find(|language| language.id == "log"))
                .flatten()
        })
}

/// JSON lines in a file whose name does not say what it is (no extension, or
/// `.out`), told by the start of its content, `sample`: the first line holds a
/// whole JSON object and the next one starts another. An ordinary JSON file is
/// one value, so it has no such second line.
#[must_use]
pub fn detect_json_lines(path: &str, sample: &[u8]) -> Option<&'static Language> {
    if !log::names::may_sniff(path) {
        return None;
    }
    let sample = sample.strip_prefix(b"\xef\xbb\xbf").unwrap_or(sample);
    let mut lines = sample
        .split(|&byte| byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.is_empty());
    let first = lines.next()?;
    let second = lines.next()?;
    let starts_object = second.first() == Some(&b'{')
        && second[1..]
            .trim_ascii_start()
            .first()
            .is_none_or(|&byte| matches!(byte, b'"' | b'}'));
    (whole_object(first) && starts_object).then(|| language_by_id("jsonl"))?
}

/// Whether `line` is one JSON object from its first byte to its last, as far as
/// its brackets and strings say.
fn whole_object(line: &[u8]) -> bool {
    if line.first() != Some(&b'{') {
        return false;
    }
    let (mut depth, mut in_string, mut escaped) = (0_usize, false, false);
    for (at, &byte) in line.iter().enumerate() {
        if in_string {
            in_string = escaped || byte != b'"';
            escaped = !escaped && byte == b'\\';
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at + 1 == line.len();
                }
            }
            _ => {}
        }
    }
    false
}

fn by_name<'a>(languages: &'a [Language], file_name: &str) -> Option<&'a Language> {
    let name = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let mut candidate = name;
    // The name itself, then without one backup or rotation suffix.
    for round in 0..2 {
        let lower = candidate.to_ascii_lowercase();
        if let Some(found) = languages.iter().find(|language| {
            language
                .file_names
                .iter()
                .any(|file| file.eq_ignore_ascii_case(&lower))
        }) {
            return Some(found);
        }
        if let Some(found) = languages.iter().find(|language| {
            language
                .name_prefixes
                .iter()
                .any(|prefix| lower.starts_with(&prefix.to_ascii_lowercase()))
        }) {
            return Some(found);
        }
        if let Some((stem, extension)) = lower.rsplit_once('.')
            && !stem.is_empty()
            && let Some(found) = languages.iter().find(|language| {
                language
                    .extensions
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(extension))
            })
        {
            return Some(found);
        }
        if round == 0
            && let Some(stripped) = strip_suffix(candidate)
        {
            candidate = stripped;
        } else {
            break;
        }
    }
    None
}

/// The name without a backup, template or rotation suffix, if it has one.
fn strip_suffix(name: &str) -> Option<&str> {
    let (stem, suffix) = name.rsplit_once('.')?;
    let suffix = suffix.to_ascii_lowercase();
    let known = matches!(
        suffix.as_str(),
        "bak" | "old" | "orig" | "dist" | "sample" | "example" | "template" | "new" | "save"
    ) || (!suffix.is_empty()
        && suffix.len() <= 3
        && suffix.bytes().all(|byte| byte.is_ascii_digit()));
    (known && !stem.is_empty()).then_some(stem)
}

/// The interpreter named by a `#!` line: `#!/bin/bash` and
/// `#!/usr/bin/env -S python3 -u` give `bash` and `python3`; a version suffix
/// is kept (`python3.12` gives `python3`). `None` without a `#!` line.
#[must_use]
pub fn interpreter(first_line: &str) -> Option<&str> {
    let rest = first_line.strip_prefix("#!")?.trim_start();
    let mut words = rest.split_whitespace();
    let mut program = words.next()?;
    if program.rsplit('/').next() == Some("env") {
        program = words.find(|word| !word.starts_with('-') && !word.contains('='))?;
    }
    let name = program.rsplit('/').next()?;
    // `python3.12` -> `python3`; `bash5` stays.
    let name = name.split_once('.').map_or(name, |(head, tail)| {
        if tail
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        {
            head
        } else {
            name
        }
    });
    (!name.is_empty()).then_some(name)
}

/// Names for a fence's info string that are neither an id nor an extension.
const FENCE_ALIASES: &[(&str, &str)] = &[
    ("pwsh", "powershell"),
    ("docker", "dockerfile"),
    ("make", "makefile"),
    ("terraform", "hcl"),
    ("python3", "python"),
    ("dotenv", "env"),
    ("batch", "bat"),
    ("console", "shell"),
    ("shell-session", "shell"),
    ("systemd", "systemd"),
    ("gettext", "po"),
    ("subrip", "srt"),
    ("golang", "go"),
    ("c#", "csharp"),
    ("c++", "cpp"),
    ("node", "javascript"),
    ("nodejs", "javascript"),
    ("mysql", "sql"),
    ("postgresql", "sql"),
    ("postgres", "sql"),
    ("sqlite", "sql"),
];

/// The language of a Markdown code fence's info string (`rust`, `bash`,
/// `{.python}`), plus one for the state; 0 when it names none. Markdown itself
/// is left out, so a fence never nests another Markdown.
#[must_use]
pub(crate) fn language_for_info(info: &str) -> u8 {
    let info = info.trim_start_matches(['{', '.']);
    let word: String = info
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '#' | '-' | '.'))
        .collect::<String>()
        .to_ascii_lowercase();
    if word.is_empty() {
        return 0;
    }
    let word = FENCE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == word)
        .map_or(word.as_str(), |(_, id)| *id);
    let index = LANGUAGES
        .iter()
        .position(|language| !matches!(language.family, Family::Markdown) && language.id == word)
        .or_else(|| {
            LANGUAGES.iter().position(|language| {
                !matches!(language.family, Family::Markdown)
                    && language
                        .extensions
                        .iter()
                        .any(|extension| extension.eq_ignore_ascii_case(word))
            })
        });
    index
        .and_then(|index| u8::try_from(index + 1).ok())
        .unwrap_or(0)
}
