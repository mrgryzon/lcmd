//! The "Preview" of a file: the file as it is meant to look, and the rules for
//! what a rendered document may show, load and open. Documents are untrusted.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use super::syntax::Language;
use crate::CancelToken;
use crate::platform::web_address::mail_attaches;

/// What a file can be rendered as. A new kind needs a renderer in the app, but
/// no new view mode or button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    /// A picture, shown by the picture decoders (also when damaged or when
    /// no decoder is there: the preview then says so).
    Picture,
    /// A Markdown document (see [`super::markdown`]).
    Markdown,
}

/// The preview of a file that is a picture (`picture`) or has the syntax
/// `language`; none when there is nothing to render.
#[must_use]
pub fn preview_kind(picture: bool, language: Option<&Language>) -> Option<PreviewKind> {
    if picture {
        Some(PreviewKind::Picture)
    } else if language.is_some_and(|language| language.id == "markdown") {
        Some(PreviewKind::Markdown)
    } else {
        None
    }
}

/// What a click on a link of a document does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// A web or mail address, opened in the default program.
    External(String),
    /// A place in the same document: the name of a heading or footnote.
    Anchor(String),
    /// Anything else (other schemes, local files, mail addresses that ask to
    /// attach a file): the target is only shown.
    Nothing,
}

/// Classifies the target of a link (see [`visible_target`]).
#[must_use]
pub fn link_target(target: &str) -> LinkTarget {
    if let Some(anchor) = target.strip_prefix('#') {
        return LinkTarget::Anchor(percent_decode(anchor).unwrap_or_else(|| anchor.to_owned()));
    }
    let Some((scheme, rest)) = target.split_once(':') else {
        return LinkTarget::Nothing;
    };
    let web = ["http", "https"]
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
        && rest.strip_prefix("//").is_some_and(|rest| !rest.is_empty());
    let mail = scheme.eq_ignore_ascii_case("mailto") && !rest.is_empty() && !mail_attaches(rest);
    if web || mail {
        LinkTarget::External(target.to_owned())
    } else {
        LinkTarget::Nothing
    }
}

/// Whether a character of a target could hide or reorder what is shown.
fn is_hidden(character: char) -> bool {
    character.is_control()
        || character.is_whitespace()
        || matches!(
            character,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{17b4}'
                | '\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// A link target with hidden, blank and direction-changing characters written
/// as `%XX`, so that what is shown is what is opened.
#[must_use]
pub fn visible_target(target: &str) -> String {
    use std::fmt::Write as _;
    let mut shown = String::with_capacity(target.len());
    for character in target.chars() {
        if is_hidden(character) {
            for byte in character.to_string().bytes() {
                let _ = write!(shown, "%{byte:02X}");
            }
        } else {
            shown.push(character);
        }
    }
    shown
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let hex = |digit: u8| char::from(digit).to_digit(16);
        if byte == b'%'
            && let [high, low, tail @ ..] = after
            && let (Some(high), Some(low)) = (hex(*high), hex(*low))
        {
            bytes.push(u8::try_from(high * 16 + low).ok()?);
            rest = tail;
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The path below the document's folder that a picture of a document names,
/// going by the text alone: none for web and other addresses, absolute paths
/// and paths that lead above the folder.
#[must_use]
pub fn picture_path(target: &str) -> Option<PathBuf> {
    let end = target.find(['?', '#']).unwrap_or(target.len());
    let decoded = percent_decode(&target[..end])?;
    // A colon in the first part is a scheme or a drive letter.
    let first = decoded.split(['/', '\\']).next().unwrap_or_default();
    if first.contains(':') || decoded.starts_with(['/', '\\']) || decoded.contains('\0') {
        return None;
    }
    let mut path = PathBuf::new();
    for component in Path::new(&decoded).components() {
        match component {
            Component::Normal(name) => path.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if !path.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

/// Reads the picture `target` of a document in `folder`, when it is a regular
/// file at or below that folder after links are followed; `None` when it must
/// not or cannot be read, or is longer than `limit`.
///
/// # Errors
///
/// `cancel` was set (kind `Interrupted`).
pub fn read_picture(
    folder: &Path,
    target: &str,
    limit: u64,
    cancel: &CancelToken,
) -> io::Result<Option<(PathBuf, Vec<u8>)>> {
    let Some(relative) = picture_path(target) else {
        return Ok(None);
    };
    let (Ok(folder), Ok(path)) = (folder.canonicalize(), folder.join(relative).canonicalize())
    else {
        return Ok(None);
    };
    // Checked before opening: opening a pipe or a device can block or act.
    if !path.starts_with(&folder) || !path.metadata().is_ok_and(|meta| meta.is_file()) {
        return Ok(None);
    }
    let Ok(file) = open_without_blocking(&path) else {
        return Ok(None);
    };
    if !file
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() <= limit)
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    let mut reader = file.take(limit.saturating_add(1));
    let mut chunk = [0; 16 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let Ok(count) = reader.read(&mut chunk) else {
            return Ok(None);
        };
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    Ok((bytes.len() as u64 <= limit).then_some((path, bytes)))
}

#[cfg(target_os = "linux")]
fn open_without_blocking(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(flags.bits()).unwrap_or_default())
        .open(path)
}

#[cfg(not(target_os = "linux"))]
fn open_without_blocking(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::syntax::language_by_id;

    #[test]
    fn the_kind_follows_the_content() {
        let markdown = language_by_id("markdown");
        assert_eq!(preview_kind(false, markdown), Some(PreviewKind::Markdown));
        assert_eq!(preview_kind(true, markdown), Some(PreviewKind::Picture));
        assert_eq!(preview_kind(false, language_by_id("json")), None);
        assert_eq!(preview_kind(false, None), None);
    }

    #[test]
    fn only_web_and_mail_addresses_are_opened() {
        let external = |text: &str| LinkTarget::External(text.to_owned());
        for (target, expected) in [
            ("http://example.org", external("http://example.org")),
            ("HTTPS://example.org/a", external("HTTPS://example.org/a")),
            ("mailto:a@example.org", external("mailto:a@example.org")),
            (
                "mailto:a@example.org?subject=b",
                external("mailto:a@example.org?subject=b"),
            ),
            (
                "mailto:a@example.org?subject=b&Attach=/etc/passwd",
                LinkTarget::Nothing,
            ),
            ("#a%20b", LinkTarget::Anchor("a b".into())),
            ("http:relative", LinkTarget::Nothing),
            ("http://", LinkTarget::Nothing),
            ("mailto:", LinkTarget::Nothing),
            ("file:///etc/passwd", LinkTarget::Nothing),
            ("javascript:alert(1)", LinkTarget::Nothing),
            ("data:text/html,x", LinkTarget::Nothing),
            ("ftp://example.org", LinkTarget::Nothing),
            ("notes.md", LinkTarget::Nothing),
            ("/etc/passwd", LinkTarget::Nothing),
            ("%68ttp://example.org", LinkTarget::Nothing),
            (" http://example.org", LinkTarget::Nothing),
        ] {
            assert_eq!(link_target(target), expected, "{target}");
        }
    }

    #[test]
    fn hidden_characters_of_a_target_are_shown() {
        assert_eq!(
            visible_target("https://a.org/\u{202e}gpj.exe\n b\u{200b}ż"),
            "https://a.org/%E2%80%AEgpj.exe%0A%20b%E2%80%8Bż"
        );
    }

    #[test]
    fn picture_paths_stay_below_the_folder() {
        for (target, expected) in [
            ("a.png", Some("a.png")),
            ("./img/a.png?x=1#y", Some("img/a.png")),
            ("img/../a%20b.png", Some("a b.png")),
            ("../a.png", None),
            ("img/../../a.png", None),
            ("%2e%2e/a.png", None),
            ("..%2fa.png", None),
            ("/a.png", None),
            ("%2fetc/a.png", None),
            ("//host/a.png", None),
            ("\\\\host\\a.png", None),
            ("http://example.org/a.png", None),
            ("file:///a.png", None),
            ("data:image/png;base64,AAAA", None),
            ("C:/a.png", None),
            ("a%00.png", None),
            ("", None),
            (".", None),
        ] {
            assert_eq!(
                picture_path(target),
                expected.map(PathBuf::from),
                "{target}"
            );
        }
    }

    #[test]
    fn only_regular_files_of_the_folder_are_read() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.png"), "secret").unwrap();
        let folder = outside.path().join("doc");
        std::fs::create_dir_all(folder.join("img/dir.png")).unwrap();
        std::fs::write(folder.join("img/a.png"), "picture").unwrap();
        let cancel = CancelToken::default();
        let read = |target: &str, limit| {
            read_picture(&folder, target, limit, &cancel)
                .unwrap()
                .map(|(_, bytes)| bytes)
        };
        assert_eq!(read("img/a.png", 7), Some(b"picture".to_vec()));
        assert_eq!(read("img/a.png", 6), None);
        assert_eq!(read("img/dir.png", 100), None);
        assert_eq!(read("img/none.png", 100), None);
        assert_eq!(read("../secret.png", 100), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(outside.path().join("secret.png"), folder.join("out.png")).unwrap();
            symlink(outside.path(), folder.join("up")).unwrap();
            symlink("img/a.png", folder.join("in.png")).unwrap();
            symlink("/dev/zero", folder.join("zero.png")).unwrap();
            symlink("loop.png", folder.join("loop.png")).unwrap();
            nix_fifo(&folder.join("pipe.png"));
            assert_eq!(read("out.png", 100), None);
            assert_eq!(read("up/secret.png", 100), None);
            assert_eq!(read("zero.png", 100), None);
            assert_eq!(read("loop.png", 100), None);
            assert_eq!(read("pipe.png", 100), None);
            assert_eq!(read("in.png", 100), Some(b"picture".to_vec()));
        }
        cancel.cancel();
        assert!(read_picture(&folder, "img/a.png", 100, &cancel).is_err());
    }

    #[cfg(unix)]
    fn nix_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }
}
