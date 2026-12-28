//! Finds the installed icon themes (freedesktop icon theme specification).
//!
//! The application passes the folders of the toolkit's icon search path; the
//! scan only reads each `<folder>/<theme>/index.theme`. The choices in
//! Preferences (file icons, interface icons) come from here.

use std::path::{Path, PathBuf};

/// An installed icon theme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconThemeInfo {
    /// The folder name, which is the theme name the toolkit takes.
    pub id: String,
    /// The name to show (`Name=` of `index.theme`, else the folder name).
    pub name: String,
}

/// Which icons the theme must provide to be offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeUse {
    /// Icons of files and folders: the theme must have a `MimeTypes` folder.
    Files,
    /// Symbolic interface icons: any theme with icon folders.
    Interface,
}

/// The themes found in `search_dirs`, sorted by display name. The first
/// folder that has a theme wins when several have the same id. `hicolor` (the
/// mandatory fallback, nearly empty) and hidden themes are left out.
#[must_use]
pub fn discover(search_dirs: &[PathBuf], usage: ThemeUse) -> Vec<IconThemeInfo> {
    let mut seen = std::collections::BTreeSet::new();
    let mut found = Vec::new();
    for dir in search_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut names = entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect::<Vec<_>>();
        names.sort();
        for id in names {
            if id == "hicolor" || seen.contains(&id) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(dir.join(&id).join("index.theme")) else {
                continue;
            };
            seen.insert(id.clone());
            if let Some(info) = parse_index(&id, &text, usage) {
                found.push(info);
            }
        }
    }
    found.sort_by_cached_key(|info| (info.name.to_lowercase(), info.id.clone()));
    found
}

/// Reads one `index.theme`; `None` when the theme is hidden or lacks the icons
/// `usage` needs.
#[must_use]
pub fn parse_index(id: &str, text: &str, usage: ThemeUse) -> Option<IconThemeInfo> {
    let mut section = String::new();
    let mut name = None;
    let mut hidden = false;
    let mut directories: Vec<String> = Vec::new();
    let mut mime_sections = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('[') {
            rest.trim_end_matches(']').clone_into(&mut section);
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if section == "Icon Theme" {
            match key {
                "Name" => name = Some(value.to_owned()),
                "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
                "Directories" | "ScaledDirectories" => {
                    directories.extend(
                        value
                            .split(',')
                            .map(str::trim)
                            .filter(|part| !part.is_empty())
                            .map(str::to_owned),
                    );
                }
                _ => {}
            }
        } else if key == "Context" && value.eq_ignore_ascii_case("mimetypes") {
            mime_sections.push(section.clone());
        }
    }
    if hidden || directories.is_empty() {
        return None;
    }
    if usage == ThemeUse::Files {
        let has_mime = mime_sections
            .iter()
            .any(|section| directories.iter().any(|directory| directory == section));
        if !has_mime {
            return None;
        }
    }
    Some(IconThemeInfo {
        id: id.to_owned(),
        name: name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| id.to_owned()),
    })
}

/// Whether `dir` contains a theme folder named `id` (used to tell an
/// uninstalled theme from a missing one).
#[must_use]
pub fn is_installed(search_dirs: &[PathBuf], id: &str) -> bool {
    !id.contains(['/', '\\'])
        && search_dirs
            .iter()
            .any(|dir: &PathBuf| Path::new(dir).join(id).join("index.theme").is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "[Icon Theme]\nName=Fancy\nDirectories=32x32/mimetypes,scalable/actions\n\n[32x32/mimetypes]\nSize=32\nContext=MimeTypes\n\n[scalable/actions]\nSize=16\nContext=Actions\n";

    #[test]
    fn file_themes_need_mimetype_icons() {
        let theme = parse_index("fancy", FULL, ThemeUse::Files).unwrap();
        assert_eq!((theme.id.as_str(), theme.name.as_str()), ("fancy", "Fancy"));
        let actions_only = "[Icon Theme]\nName=Sym\nDirectories=scalable/actions\n[scalable/actions]\nContext=Actions\n";
        assert!(parse_index("sym", actions_only, ThemeUse::Files).is_none());
        assert!(parse_index("sym", actions_only, ThemeUse::Interface).is_some());
    }

    #[test]
    fn hidden_and_cursor_themes_are_skipped() {
        let hidden = "[Icon Theme]\nName=H\nHidden=true\nDirectories=a\n";
        assert!(parse_index("h", hidden, ThemeUse::Interface).is_none());
        let cursors = "[Icon Theme]\nName=Cursors\n";
        assert!(parse_index("c", cursors, ThemeUse::Interface).is_none());
    }

    #[test]
    fn name_falls_back_to_the_folder_name() {
        let text = "[Icon Theme]\nDirectories=a\n";
        assert_eq!(
            parse_index("plain", text, ThemeUse::Interface)
                .unwrap()
                .name,
            "plain"
        );
    }

    #[test]
    fn discover_lists_sorted_themes_once() {
        let root = std::env::temp_dir().join(format!("lcmd-icon-themes-{}", std::process::id()));
        let (one, two) = (root.join("one"), root.join("two"));
        for (dir, id, name) in [
            (&one, "zeta", "Alpha"),
            (&one, "hicolor", "Hicolor"),
            (&two, "zeta", "Shadowed"),
            (&two, "beta", "Beta"),
        ] {
            let theme = dir.join(id);
            std::fs::create_dir_all(&theme).unwrap();
            std::fs::write(
                theme.join("index.theme"),
                FULL.replace("Name=Fancy", &format!("Name={name}")),
            )
            .unwrap();
        }
        let found = discover(
            &[one.clone(), two.clone(), root.join("missing")],
            ThemeUse::Files,
        );
        let ids = found.iter().map(|t| t.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids, ["zeta", "beta"]);
        assert_eq!(found[0].name, "Alpha");
        assert!(is_installed(&[one, two], "beta"));
        assert!(!is_installed(std::slice::from_ref(&root), "../x"));
        let _ = std::fs::remove_dir_all(root);
    }
}
