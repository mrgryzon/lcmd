//! The check of `skin.css`: it must not load anything from outside the skin's
//! folder. `@import` is refused, and every `url()` must be a relative path
//! that stays inside the folder once symbolic links are resolved.
//!
//! The scan follows the CSS tokenizer as far as it matters and refuses what it
//! does not need to understand: a backslash outside strings and comments (so
//! that `\75rl(` cannot spell `url(`), unterminated strings, comments and
//! `url()`. The accepted `url()`s are rewritten to the `file:` URI of the file
//! they resolved to, so the toolkit never reads the path the author wrote.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use crate::i18n::{Fill, gettext};

/// The accepted style sheet.
#[derive(Debug, Default, PartialEq)]
pub struct CheckedCss {
    pub css: String,
    /// The files the style sheet loads, resolved.
    pub files: Vec<PathBuf>,
}

/// Checks `css`, the style sheet of the skin in `folder`. The error says why
/// it is refused.
pub fn check(css: &str, folder: &Path) -> Result<CheckedCss, String> {
    let root = folder.canonicalize().map_err(|error| error.to_string())?;
    let mut scanner = Scanner {
        chars: css
            .strip_prefix('\u{feff}')
            .unwrap_or(css)
            .chars()
            .collect(),
        at: 0,
        out: String::with_capacity(css.len()),
    };
    let mut files = Vec::new();
    while let Some(next) = scanner.peek(0) {
        match next {
            '/' if scanner.peek(1) == Some('*') => scanner.comment()?,
            '"' | '\'' => {
                let raw = scanner.string()?;
                scanner.out.push_str(&raw);
            }
            '\\' => {
                return Err(gettext(
                    "backslashes are only allowed inside quotes and comments",
                ));
            }
            '\0' => return Err(gettext("the file is not text")),
            // A token of its own: the name after it starts anew.
            '<' if (1..4).all(|i| scanner.peek(i) == "<!--".chars().nth(i)) => {
                for _ in 0..4 {
                    scanner.copy();
                }
            }
            '@' => {
                scanner.copy();
                let word = scanner.name();
                if word.eq_ignore_ascii_case("import") {
                    return Err(gettext("@import is not allowed"));
                }
                scanner.out.push_str(&word);
            }
            c if is_name(c) => {
                let word = scanner.name();
                if word.eq_ignore_ascii_case("url") && scanner.peek(0) == Some('(') {
                    let path = scanner.url()?;
                    let file = resolve(&root, &path)?;
                    let _ = write!(scanner.out, "url(\"{}\")", file_uri(&file));
                    files.push(file);
                } else {
                    scanner.out.push_str(&word);
                }
            }
            _ => scanner.copy(),
        }
    }
    Ok(CheckedCss {
        css: scanner.out,
        files,
    })
}

/// A character of a CSS name (identifiers, numbers with units, hash names).
fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

fn is_newline(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{c}')
}

struct Scanner {
    chars: Vec<char>,
    at: usize,
    out: String,
}

impl Scanner {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn copy(&mut self) {
        if let Some(c) = self.peek(0) {
            self.out.push(c);
            self.at += 1;
        }
    }

    fn name(&mut self) -> String {
        let start = self.at;
        while self.peek(0).is_some_and(is_name) {
            self.at += 1;
        }
        self.chars[start..self.at].iter().collect()
    }

    /// A comment is replaced by an empty one.
    fn comment(&mut self) -> Result<(), String> {
        self.at += 2;
        while let Some(c) = self.peek(0) {
            if c == '*' && self.peek(1) == Some('/') {
                self.at += 2;
                self.out.push_str("/**/");
                return Ok(());
            }
            self.at += 1;
        }
        Err(gettext("a comment is not closed"))
    }

    /// A quoted string, as written (with its quotes).
    fn string(&mut self) -> Result<String, String> {
        let unclosed = || gettext("a quoted text is not closed");
        let start = self.at;
        let quote = self.peek(0);
        self.at += 1;
        loop {
            let c = self.peek(0).ok_or_else(unclosed)?;
            self.at += 1;
            if Some(c) == quote {
                return Ok(self.chars[start..self.at].iter().collect());
            }
            if is_newline(c) || c == '\0' {
                return Err(unclosed());
            }
            if c == '\\' {
                // An escaped character, or a continued line (CR LF is one).
                if self.peek(0) == Some('\r') && self.peek(1) == Some('\n') {
                    self.at += 1;
                }
                self.peek(0).ok_or_else(unclosed)?;
                self.at += 1;
            }
        }
    }

    fn spaces(&mut self) {
        while self
            .peek(0)
            .is_some_and(|c| c == ' ' || c == '\t' || is_newline(c))
        {
            self.at += 1;
        }
    }

    /// The path of a `url(` … `)`, the scanner being at the `(`.
    fn url(&mut self) -> Result<String, String> {
        let malformed = || gettext("a url() is not written correctly");
        self.at += 1;
        self.spaces();
        let path = if matches!(self.peek(0), Some('"' | '\'')) {
            let raw = self.string()?;
            raw[1..raw.len() - 1].to_owned()
        } else {
            let start = self.at;
            while self
                .peek(0)
                .is_some_and(|c| !c.is_whitespace() && !matches!(c, ')' | '(' | '"' | '\''))
            {
                self.at += 1;
            }
            self.chars[start..self.at].iter().collect()
        };
        self.spaces();
        if self.peek(0) != Some(')') {
            return Err(malformed());
        }
        self.at += 1;
        if path.contains('\\') || path.chars().any(char::is_control) {
            return Err(malformed());
        }
        Ok(path)
    }
}

/// The file a `url()` of the skin in `root` (canonical) stands for.
fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    inside(root, path).ok_or_else(|| {
        // Translators: {path} is what a skin's style sheet wrote in url().
        gettext("url({path}) is not a file inside the skin's folder").fill(&[("path", &path)])
    })
}

/// The regular file that the relative `path` names inside the skin in `root`
/// (canonical), once symbolic links are resolved.
pub(super) fn inside(root: &Path, path: &str) -> Option<PathBuf> {
    // A colon would be a URI scheme (or a drive letter on Windows).
    if path.is_empty() || path.contains(':') {
        return None;
    }
    let relative = Path::new(path);
    if !relative.components().all(|part| {
        matches!(
            part,
            Component::Normal(_) | Component::CurDir | Component::ParentDir
        )
    }) {
        return None;
    }
    let file = root.join(relative).canonicalize().ok()?;
    (file.starts_with(root) && file.is_file()).then_some(file)
}

/// The `file:` URI of an absolute path, every byte but the plain ones escaped.
fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    // Windows canonical paths start with `\\?\`.
    #[cfg(windows)]
    let text = text.trim_start_matches(r"\\?\").replace('\\', "/");
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        uri.push('/');
    }
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let bytes = text.as_bytes();
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A skin folder `skin/` with `a.png` and `pictures/b.png`, and `secret`
    /// beside it.
    fn folder() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let skin = root.path().join("skin");
        std::fs::create_dir_all(skin.join("pictures")).unwrap();
        std::fs::write(skin.join("a.png"), "a").unwrap();
        std::fs::write(skin.join("pictures/b b.png"), "b").unwrap();
        std::fs::write(root.path().join("secret"), "s").unwrap();
        (root, skin)
    }

    #[test]
    fn plain_css_and_inner_files_pass() {
        let (_root, skin) = folder();
        for css in [
            "button { color: red; }",
            "/* url(/etc/passwd) @import */ a { content: \"url(/x) @import \\\" \"; }",
            "@define-color accent_bg_color #fff;\n@keyframes spin { to { opacity: 1 } }",
            "a { background-image: url(a.png) }",
            "a { background-image: URL( \"./pictures/b b.png\" ) }",
            "a { border-image: url('pictures/../a.png') 4; }",
            "a { -gtk-icon-source: -gtk-recolor(url(a.png)) }",
        ] {
            assert!(check(css, &skin).is_ok(), "{css}: {:?}", check(css, &skin));
        }
    }

    #[test]
    fn urls_are_rewritten_to_the_resolved_file() {
        let (_root, skin) = folder();
        let checked = check("a { x: url(\"pictures/b b.png\"); }", &skin).unwrap();
        let file = skin.canonicalize().unwrap().join("pictures/b b.png");
        assert_eq!(checked.files, std::slice::from_ref(&file));
        assert_eq!(
            checked.css,
            format!("a {{ x: url(\"{}\"); }}", file_uri(&file))
        );
        assert!(checked.css.contains("b%20b.png"), "{}", checked.css);
    }

    #[test]
    fn bypass_attempts_are_refused() {
        let (root, skin) = folder();
        let outside = root.path().join("secret");
        let absolute = outside.display().to_string();
        let attempts = [
            "@import \"other.css\";".to_owned(),
            "@import url(a.png);".to_owned(),
            "@IMPORT 'a.png';".to_owned(),
            "@/**/import 'x';@import 'x';".to_owned(),
            "@\\69mport 'x';".to_owned(),
            "a { x: \\75rl(/etc/passwd) }".to_owned(),
            "a { x: u\\72l(/etc/passwd) }".to_owned(),
            "a { x: \\000075\\72\\6c(../secret) }".to_owned(),
            "a { x: url(../secret) }".to_owned(),
            "a { x: url(pictures/../../secret) }".to_owned(),
            format!("a {{ x: url({absolute}) }}"),
            format!("a {{ x: url(\"{absolute}\") }}"),
            format!("a {{ x: url(\"file://{absolute}\") }}"),
            "a { x: url(http://example.invalid/x.png) }".to_owned(),
            "a { x: url(data:image/png;base64,AAAA) }".to_owned(),
            "a { x: url(resource:///org/x) }".to_owned(),
            "a { x: url(//example.invalid/x) }".to_owned(),
            "a { x: url(\"..\\2f secret\") }".to_owned(),
            "a { x: url(%2e%2e/secret) }".to_owned(),
            "a { x: url(\"a.png\" \"../secret\") }".to_owned(),
            "a { x: url(a.png/**/) }".to_owned(),
            "a { x: url(a.png".to_owned(),
            "a { x: url('a.png) }".to_owned(),
            "a { x: url(\"a\n.png\") }".to_owned(),
            "a { x: url() }".to_owned(),
            "a { x: url(.) }".to_owned(),
            "a { x: url(pictures) }".to_owned(),
            "a { x: url(missing.png) }".to_owned(),
            "a { x: -gtk-scaled(url(a.png), url(../secret)) }".to_owned(),
            "\"unclosed\n\" url(../secret)".to_owned(),
            "/* unclosed url(../secret)".to_owned(),
            "a { x: 1px\0 }".to_owned(),
            "<!--url(../secret)".to_owned(),
        ];
        for css in &attempts {
            assert!(check(css, &skin).is_err(), "{css:?} passed");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_out_of_the_folder_is_refused() {
        let (root, skin) = folder();
        std::os::unix::fs::symlink(root.path().join("secret"), skin.join("link")).unwrap();
        std::os::unix::fs::symlink(root.path(), skin.join("up")).unwrap();
        std::os::unix::fs::symlink(skin.join("a.png"), skin.join("inner")).unwrap();
        assert!(check("a { x: url(link) }", &skin).is_err());
        assert!(check("a { x: url(up/secret) }", &skin).is_err());
        assert!(check("a { x: url(inner) }", &skin).is_ok());
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_text_never_panics_and_loads_only_inner_files(
            css in "([a-z@/*\"'\\\\()._ :;{}\n-]|url\\(|a\\.png|\\.\\./){0,30}",
        ) {
            let (_root, skin) = folder();
            if let Ok(checked) = check(&css, &skin) {
                let inside = skin.canonicalize().unwrap();
                proptest::prop_assert!(checked.files.iter().all(|file| file.starts_with(&inside)));
            }
        }
    }
}
