//! Name masks of copy and move targets: `/backup/*.bak` copies `a.txt` to
//! `/backup/a.bak` (as in Total Commander).
//!
//! The last part of the typed target is a mask when it contains `*` or `?`
//! ([`split_target`]); [`apply_name_mask`] turns a source name and a mask into
//! the name of the copy. The mask applies to the top-level sources only: a copied
//! folder gets the masked name, the files inside keep theirs.

/// The folder and the name mask of a typed target, or `None` when its last part
/// holds no `*` or `?` (the whole text is then a path, as before).
///
/// The folder text is what stands before the last separator, kept with its root
/// (`/*.bak` gives `/`); it is empty when the text is only a mask. A text that
/// ends in a separator has no last part and so no mask.
#[must_use]
pub fn split_target(text: &str) -> Option<(&str, &str)> {
    let at = text.rfind(is_separator).map_or(0, |at| at + 1);
    let (folder, last) = text.split_at(at);
    if !last.contains(['*', '?']) {
        return None;
    }
    // Keep the root of "/*.bak"; otherwise drop the separator.
    let folder = if folder.len() > 1 {
        folder.strip_suffix(is_separator).unwrap_or(folder)
    } else {
        folder
    };
    Some((folder, last))
}

fn is_separator(ch: char) -> bool {
    ch == '/' || (cfg!(windows) && ch == '\\')
}

/// Splits a name at its last dot into the name part and the extension. A dot at
/// the start (`.bashrc`) does not start an extension.
fn split_extension(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.') {
        Some(at) if at > 0 => (&name[..at], Some(&name[at + 1..])),
        _ => (name, None),
    }
}

/// Splits a mask at its first dot that is not its first character: a leading
/// dot is a literal character of the name part (`.*` hides a copy), and the
/// extension part may hold dots itself (`*.*.orig`).
fn split_mask(mask: &str) -> (&str, Option<&str>) {
    let first = mask.chars().next().map_or(0, char::len_utf8);
    match mask[first..].find('.') {
        Some(at) => (&mask[..first + at], Some(&mask[first + at + 1..])),
        None => (mask, None),
    }
}

/// Fills one part of a mask: `*` is the whole source part, `?` the source
/// character at its position (nothing when the source part is shorter).
fn fill(mask: &str, source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::new();
    for (index, ch) in mask.chars().enumerate() {
        match ch {
            '*' => out.push_str(source),
            '?' => out.extend(chars.get(index)),
            other => out.push(other),
        }
    }
    out
}

/// The name a copy of `source` gets under `mask`.
///
/// The source name is split at its last dot (a leading dot does not count) into
/// a name part and an extension; the mask is split at its first dot that is not
/// its first character (a leading dot is a literal character of the name
/// part, so `.*` gives `.a.txt`; the extension part may contain dots, so
/// `*.*.orig` gives `a.txt.orig`). In the name part of the mask `*` is the source name
/// without its extension; in the extension part `*` is the source extension; `?`
/// is the source character at the same position of the same part (nothing if
/// the source is shorter). A mask without such a dot keeps the source extension
/// (`*_old` gives `a_old.txt`); to drop it end the mask in a dot (`*.`). A dot
/// left at the end by an empty extension is removed, unless the source name
/// ended in a dot itself (`*` and `*.*` always give the source name back). A
/// mask that starts with `.*` does not add a second dot to a source that starts
/// with one (`.*` leaves `.bashrc` unchanged); other masks keep their dot
/// (`.old_*` gives `.old_.bashrc`).
///
/// The result is always a usable file name: `/`, `\` and NUL in it become `_`
/// (so it is a single path component); when it would be empty, `.` or `..` the
/// source name is used instead (and `_` if that is no usable name either), so
/// a mask can neither leave the folder nor name the folder itself.
#[must_use]
pub fn apply_name_mask(source: &str, mask: &str) -> String {
    let (stem, extension) = split_extension(source);
    // A hidden source is not hidden twice: `.*` leaves `.bashrc` as it is (the
    // `*` brings the source's own dot). Other masks (`.old_*`) keep their dot.
    let mask = if source.starts_with('.') && mask.starts_with(".*") {
        &mask[1..]
    } else {
        mask
    };
    let (mask_stem, mask_extension) = split_mask(mask);
    let mut name = fill(mask_stem, stem);
    match mask_extension {
        Some(mask_extension) => {
            let filled = fill(mask_extension, extension.unwrap_or_default());
            // A dot the source had stays: `*.*` keeps `a.` as it is.
            let kept = extension == Some("") && !mask_extension.is_empty();
            let extension = filled;
            if !extension.is_empty() || kept {
                name.push('.');
                name.push_str(&extension);
            }
        }
        None => {
            if let Some(extension) = extension {
                name.push('.');
                name.push_str(extension);
            }
        }
    }
    let name = sanitize(&name);
    if usable(&name) {
        return name;
    }
    let source = sanitize(source);
    if usable(&source) {
        source
    } else {
        "_".to_owned()
    }
}

/// The first of `sources` (names) that `mask` leaves unchanged, so that copying
/// it under the mask in its own folder would copy it onto itself; `None` when
/// every name changes. "Copy here" refuses such a mask.
#[must_use]
pub fn first_unchanged<'a>(sources: &[&'a str], mask: &str) -> Option<&'a str> {
    sources
        .iter()
        .copied()
        .find(|source| apply_name_mask(source, mask) == *source)
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | '\0') {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

fn usable(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn mask_table() {
        for (source, mask, expected) in [
            ("a.txt", "*.bak", "a.bak"),
            ("a.txt", "*_old.*", "a_old.txt"),
            ("a.txt", "*", "a.txt"),
            ("a.txt", "*.*", "a.txt"),
            ("a.txt", "*_old", "a_old.txt"),
            ("a.txt", "*.", "a"),
            ("README", "*_old.*", "README_old"),
            ("README", "*.bak", "README.bak"),
            ("a.tar.gz", "*.bak", "a.tar.bak"),
            ("a.tar.gz", "*.*", "a.tar.gz"),
            ("report.txt", "r??.*", "rep.txt"),
            ("report.txt", "new_*.*", "new_report.txt"),
            ("ab.txt", "???.*", "ab.txt"),
            ("a.txt", "x.*", "x.txt"),
            ("a.txt", "*.t?t", "a.txt"),
            ("a.txt", "*.?", "a.t"),
            (".bashrc", "*.bak", ".bashrc.bak"),
            ("a.txt", "*", "a.txt"),
            ("Ünï.txt", "?_*.bak", "Ü_Ünï.bak"),
            ("a.txt", "*.*.bak", "a.txt.bak"),
            ("a.txt", "*.*_old", "a.txt_old"),
            ("a.txt", "*.x*", "a.xtxt"),
            ("a.txt", "*.*.orig", "a.txt.orig"),
            ("a.txt", ".*", ".a.txt"),
            ("a.txt", ".*.*", ".a.txt"),
            ("a.txt", "old_*", "old_a.txt"),
            ("a.tar.gz", "*.*.orig", "a.tar.gz.orig"),
            ("a.tar.gz", "*.zip", "a.tar.zip"),
            (".bashrc", ".*", ".bashrc"),
            (".bashrc", ".*.*", ".bashrc"),
            (".bashrc", ".old_*", ".old_.bashrc"),
            (".bashrc", ".?*", ".b.bashrc"),
            ("README", "*.*", "README"),
            ("README", "*.md", "README.md"),
            ("a.", "*", "a."),
            ("a.", "*.*", "a."),
            (".bashrc", "*.*", ".bashrc"),
            (".config.bak", "*", ".config.bak"),
            (".config.bak", "*.*", ".config.bak"),
            ("..a", "*.*", "..a"),
            ("a..b", "*.*", "a..b"),
            ("a.tar.gz", "*", "a.tar.gz"),
            ("Ünï.tär", "*.*", "Ünï.tär"),
        ] {
            assert_eq!(apply_name_mask(source, mask), expected, "{source} {mask}");
        }
    }

    #[test]
    fn dangerous_results_fall_back_to_the_source() {
        assert_eq!(apply_name_mask("a.txt", "."), "..txt");
        assert_eq!(apply_name_mask("a.txt", ".."), "a.txt");
        assert_eq!(apply_name_mask("a.txt", "?."), "a");
        assert_eq!(apply_name_mask("a.txt", "*/x"), "a_x.txt");
        assert_eq!(apply_name_mask("a.txt", "../*"), ".._txt");
        assert_eq!(apply_name_mask("a", ".."), "a");
        assert_eq!(apply_name_mask("", ".."), "_");
        assert_eq!(apply_name_mask("..", "*."), "_");
    }

    #[test]
    fn finds_the_name_a_mask_leaves_unchanged() {
        let names = ["a.txt", "b.txt", "README"];
        assert_eq!(first_unchanged(&names, "*_copy.*"), None);
        assert_eq!(first_unchanged(&names, "*"), Some("a.txt"));
        assert_eq!(first_unchanged(&names, "*.*"), Some("a.txt"));
        assert_eq!(first_unchanged(&names, "*.txt"), Some("a.txt"));
        assert_eq!(first_unchanged(&[".bashrc"], ".*"), Some(".bashrc"));
        assert_eq!(first_unchanged(&names, ".*"), None);
        assert_eq!(first_unchanged(&["x.txt", "a.txt"], "a.*"), Some("a.txt"));
        assert_eq!(first_unchanged(&[], "*"), None);
    }

    #[test]
    fn splits_the_target() {
        assert_eq!(split_target("/backup/*.bak"), Some(("/backup", "*.bak")));
        assert_eq!(split_target("*.bak"), Some(("", "*.bak")));
        assert_eq!(split_target("/*.bak"), Some(("/", "*.bak")));
        assert_eq!(split_target("a/b/c?"), Some(("a/b", "c?")));
        assert_eq!(
            split_target("smb://host/share/*_old.*"),
            Some(("smb://host/share", "*_old.*"))
        );
        assert_eq!(split_target("/backup/new.txt"), None);
        assert_eq!(split_target("/back*up/"), None);
        assert_eq!(split_target("/back?up/new"), None);
        assert_eq!(split_target(""), None);
    }

    proptest! {
        #[test]
        fn result_is_a_single_usable_name(source in ".{0,24}", mask in ".{0,24}") {
            let name = apply_name_mask(&source, &mask);
            prop_assert!(!name.is_empty());
            prop_assert!(name != "." && name != "..");
            prop_assert!(!name.contains(['/', '\\', '\0']));
        }

        #[test]
        fn result_is_a_single_usable_name_with_dots(
            source in "[a-z.?*/\\\\]{0,12}",
            mask in "[a-z.?*/\\\\]{0,12}",
        ) {
            let name = apply_name_mask(&source, &mask);
            prop_assert!(!name.is_empty());
            prop_assert!(name != "." && name != "..");
            prop_assert!(!name.contains(['/', '\\', '\0']));
        }

        #[test]
        fn star_is_the_identity(source in "[^/\\\\\0]{1,24}") {
            prop_assume!(source != "." && source != "..");
            prop_assert_eq!(apply_name_mask(&source, "*"), source.clone());
            prop_assert_eq!(apply_name_mask(&source, "*.*"), source);
        }

        #[test]
        fn star_is_the_identity_with_dots(source in "[a-z.]{1,12}") {
            prop_assume!(source != "." && source != "..");
            prop_assert_eq!(apply_name_mask(&source, "*"), source.clone());
            prop_assert_eq!(apply_name_mask(&source, "*.*"), source);
        }
    }
}
