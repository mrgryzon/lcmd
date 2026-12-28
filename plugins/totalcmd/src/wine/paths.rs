//! Files Windows programs get, some of them through links with other names.

use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;

use crate::temporary::{Folder, Target, is_device};
use crate::windows_names::{is_possible, is_possible_in_name, to_windows};

/// A name Windows can have for the file at `path`, as similar as possible: some plugins
/// look at the ending, and those for single compressed files name their contents after it.
fn possible_name(path: &str) -> String {
    const LONGEST: usize = 100;
    let name = path.rsplit('/').next().unwrap_or_default();
    let mut name: String = name
        .trim_end_matches(['.', ' '])
        .chars()
        .map(|c| if is_possible_in_name(c) { c } else { '_' })
        .collect();
    if name.len() > LONGEST {
        let ending = Path::new(&name)
            .extension()
            .and_then(|ending| ending.to_str());
        let ending = ending.filter(|ending| ending.len() < 20);
        name = ending.map_or("archive".into(), |ending| format!("archive.{ending}"));
    }
    if name.is_empty() || is_device(&name) {
        name.insert(0, '_');
    }
    name
}

/// The path of an archive or another file for the plugin.
pub struct Translated {
    pub path: String,
    /// The link with a plain name the path leads to, when one was needed. It must live
    /// as long as the plugin uses the path.
    pub link: Option<Target>,
}

/// Translates the path of an archive. One Windows cannot express gets a link in `folder`.
pub fn translate(path: &str, drive: char, folder: &Folder) -> io::Result<Translated> {
    if let Some(path) = to_windows(path, drive) {
        return Ok(Translated { path, link: None });
    }
    let link = folder.new_target(&possible_name(path))?;
    symlink(path, &link.path)?;
    let path = link.path.to_str().and_then(|path| to_windows(path, drive));
    let path = path.ok_or_else(|| {
        io::Error::other("The folder for temporary files has a name Windows cannot express.")
    })?;
    Ok(Translated {
        path,
        link: Some(link),
    })
}

/// Translates the path of a file that need not be there yet; its name is a plain one of
/// lcmd. When Windows cannot express the folder, that gets a link.
pub fn translate_new(path: &str, drive: char, folder: &Folder) -> io::Result<Translated> {
    if let Some(path) = to_windows(path, drive) {
        return Ok(Translated { path, link: None });
    }
    let impossible = || io::Error::other("Windows cannot express the name of a temporary file.");
    let (parent, name) = path.rsplit_once('/').ok_or_else(impossible)?;
    if !is_possible(name) {
        return Err(impossible());
    }
    let mut translated = translate(parent, drive, folder)?;
    translated.path = format!("{}\\{name}", translated.path);
    Ok(translated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_windows_cannot_express_gets_a_link() {
        let parent = lcmd_vfs::temp::dir("lcmd-tc").unwrap();
        let folder = Folder::new(parent.path()).unwrap();
        let translate = |name: &str| {
            let path = parent.path().join(name);
            std::fs::write(&path, name).unwrap();
            translate(path.to_str().unwrap(), 'Q', &folder).unwrap()
        };
        let plain = translate("a.7z");
        assert!(plain.link.is_none() && plain.path.ends_with("\\a.7z"));
        for (name, expected) in [
            ("a:b.7z", "\\a_b.7z"),
            ("a\\b ż.tar.x y", "\\a_b ż.tar.x y"),
            ("nul", "\\_nul"),
            ("a.b.", "\\a.b"),
            (". .", "\\_"),
            (&format!("{}:.7z", "ż".repeat(100)), "\\archive.7z"),
            (&format!("a:.{}", "x".repeat(150)), "\\archive"),
        ] {
            let translated = translate(name);
            let link = translated.link.unwrap();
            assert_eq!(std::fs::read_to_string(&link.path).unwrap(), name);
            assert!(translated.path.starts_with("Q:\\"));
            assert!(translated.path.ends_with(expected), "{}", translated.path);
            let path = link.path.clone();
            drop(link);
            assert!(std::fs::symlink_metadata(path).is_err());
        }
    }

    #[test]
    fn a_new_file_goes_through_a_link_to_its_folder() {
        let parent = lcmd_vfs::temp::dir("lcmd-tc").unwrap();
        let folder = Folder::new(parent.path()).unwrap();
        let plain = translate_new("/a/b/file", 'Q', &folder).unwrap();
        assert!(plain.link.is_none() && plain.path == "Q:\\a\\b\\file");
        let odd = parent.path().join("a:b");
        std::fs::create_dir(&odd).unwrap();
        let path = odd.join("file");
        let translated = translate_new(path.to_str().unwrap(), 'Q', &folder).unwrap();
        assert!(translated.path.ends_with("\\a_b\\file"));
        let link = translated.link.unwrap();
        std::fs::write(link.path.join("file"), "x").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x");
        drop(link);
        assert!(path.exists(), "the folder went with its link");
        let nul = odd.join("nul");
        assert!(translate_new(nul.to_str().unwrap(), 'Q', &folder).is_err());
    }
}
