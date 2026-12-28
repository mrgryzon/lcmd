//! Opening files with packaged (Store) applications on Windows, such as Paint,
//! Photos and Notepad.
//!
//! A packaged application has no command line: Windows activates it by its app
//! user model ID (`Microsoft.Paint_8wekyb3d8bbwe!App`). `GIO` does that with
//! the first verb it finds anywhere in the package, also one that the package
//! declares only for other file types, and Windows then refuses the file
//! (`0x80270254`: Paint has "open" for `.paint` files and "edit" for
//! pictures). So these applications are started as Explorer does it: Windows
//! registers a file class (`ProgID`) for each group of types of a package,
//! and the shell opens the file with that class and its default verb.
//!
//! An application without such a class for a type cannot open it and is not
//! offered ([`Handlers`]).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use super::app_list::is_packaged_id;
#[cfg(windows)]
use super::shell_open;
use crate::i18n::gettext;

/// The packaged applications registered for one file type.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Handlers {
    /// Lowercase app user model ID to the file class that opens the type.
    classes: HashMap<String, String>,
}

impl Handlers {
    /// The packaged applications for `extension` (with its dot). Reads the
    /// registry; none on other platforms.
    #[must_use]
    pub fn for_extension(extension: &str) -> Self {
        Self::from_pairs(registered(extension))
    }

    /// From pairs of an app user model ID and a file class; the first class of
    /// an application counts.
    fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut classes = HashMap::new();
        for (id, class) in pairs {
            if is_packaged_id(&id) {
                classes.entry(id.to_lowercase()).or_insert(class);
            }
        }
        Self { classes }
    }

    /// Whether the application with this app user model ID opens the type.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.class(id).is_some()
    }

    /// Whether one of these applications is not in `ids` (in any case).
    #[must_use]
    pub fn any_missing<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> bool {
        let ids: HashSet<String> = ids.into_iter().map(str::to_lowercase).collect();
        self.classes.keys().any(|id| !ids.contains(id))
    }

    fn class(&self, id: &str) -> Option<&str> {
        self.classes.get(&id.to_lowercase()).map(String::as_str)
    }
}

/// Opens `path` with the packaged application `id`. The shell may take a
/// while and runs a message loop meanwhile: call it on a background thread.
///
/// # Errors
/// The application does not take this type of file, or the shell's failure;
/// always an error on other platforms.
pub fn open(path: &Path, id: &str) -> io::Result<()> {
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()));
    let handlers = extension
        .map(|extension| Handlers::for_extension(&extension))
        .unwrap_or_default();
    let Some(class) = handlers.class(id) else {
        return Err(io::Error::other(gettext(
            "the application does not open files of this type",
        )));
    };
    execute(path, class)
}

/// The app user model ID of the packaged application the user (or Windows for
/// them) chose for `extension` (with its dot). `None` for a classic program or no
/// choice, and on other platforms. The chosen class need not be one of those
/// registered for the type: Photos has several.
#[must_use]
pub fn default_id(extension: &str) -> Option<String> {
    chosen(extension).filter(|id| is_packaged_id(id))
}

#[cfg(windows)]
fn chosen(extension: &str) -> Option<String> {
    let class = windows_registry::CURRENT_USER
        .open(format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{extension}\UserChoice"
        ))
        .and_then(|key| key.get_string("ProgId"))
        .ok()?;
    application_id(&class)
}

#[cfg(not(windows))]
fn chosen(_extension: &str) -> Option<String> {
    None
}

/// The app user model ID of the application a file class belongs to.
#[cfg(windows)]
fn application_id(class: &str) -> Option<String> {
    windows_registry::CLASSES_ROOT
        .open(format!(r"{class}\Application"))
        .and_then(|key| key.get_string("AppUserModelID"))
        .ok()
}

/// The app user model IDs and file classes registered for `extension`.
#[cfg(windows)]
fn registered(extension: &str) -> Vec<(String, String)> {
    let Ok(classes) = windows_registry::CLASSES_ROOT.open(format!(r"{extension}\OpenWithProgids"))
    else {
        return Vec::new();
    };
    let Ok(values) = classes.values() else {
        return Vec::new();
    };
    values
        .filter_map(|(class, _)| Some((application_id(&class)?, class)))
        .collect()
}

#[cfg(not(windows))]
fn registered(_extension: &str) -> Vec<(String, String)> {
    Vec::new()
}

#[cfg(windows)]
fn execute(path: &Path, class: &str) -> io::Result<()> {
    use winsafe::co;

    if let Some(reason) = shell_open::refusal(path) {
        return Err(io::Error::other(reason));
    }
    let (file, directory) = shell_open::shell_arguments(path);
    let file = file.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    // The shell wants COM on the calling thread; one that already chose
    // another apartment keeps it.
    let _com = winsafe::CoInitializeEx(co::COINIT::APARTMENTTHREADED | co::COINIT::DISABLE_OLE1DDE);
    let result = winsafe::ShellExecuteEx(&winsafe::SHELLEXECUTEINFO {
        // The thread has no message loop and may end right after the call, so
        // the shell must finish first; lcmd reports errors itself.
        mask: co::SEE_MASK::NOASYNC | co::SEE_MASK::FLAG_NO_UI,
        file,
        directory: directory.as_deref().and_then(Path::to_str),
        show: co::SW::SHOWNORMAL,
        class: Some(class),
        ..Default::default()
    });
    match result {
        Ok(()) | Err(co::ERROR::CANCELLED) => Ok(()),
        Err(error) => Err(i32::try_from(error.raw())
            .map_or_else(|_| io::Error::other(error), io::Error::from_raw_os_error)),
    }
}

#[cfg(not(windows))]
fn execute(_path: &Path, _class: &str) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAINT: &str = "Microsoft.Paint_8wekyb3d8bbwe!App";

    #[test]
    fn a_package_is_found_by_its_id_in_any_case() {
        let pair = |id: &str, class: &str| (id.to_owned(), class.to_owned());
        let handlers = Handlers::from_pairs([
            pair("MSEdge", "MSEdgeHTM"),
            pair(PAINT, "AppXpictures"),
            pair(PAINT, "AppXother"),
        ]);
        assert_eq!(handlers.class(PAINT), Some("AppXpictures"));
        assert!(handlers.contains(&PAINT.to_lowercase()));
        // A classic program with an ID of its own is started by its command.
        assert!(!handlers.contains("MSEdge"));
        assert!(!handlers.contains("Microsoft.Windows.Photos_8wekyb3d8bbwe!App"));
        assert!(handlers.any_missing(["notepad.exe"]));
        assert!(!handlers.any_missing(["notepad.exe", PAINT]));
        assert!(!Handlers::default().any_missing([]));
    }

    /// Refused before the shell is asked, so this starts nothing on Windows.
    #[test]
    fn an_application_that_does_not_take_the_type_is_not_started() {
        for name in ["picture.lcmdzzz", "picture"] {
            let error = open(&std::env::temp_dir().join(name), PAINT).unwrap_err();
            assert!(error.to_string().contains("this type"), "{name}: {error}");
        }
    }

    /// Every Windows since 8 has some packaged application; where one is
    /// registered for a type, its file class exists.
    #[cfg(windows)]
    #[test]
    fn registered_classes_belong_to_packages() {
        for extension in [".png", ".txt", ".mp3", ".lcmdzzz"] {
            assert!(default_id(extension).is_none_or(|id| is_packaged_id(&id)));
            for (id, class) in Handlers::for_extension(extension).classes {
                assert!(is_packaged_id(&id), "{id}");
                assert!(
                    windows_registry::CLASSES_ROOT.open(&class).is_ok(),
                    "{class}"
                );
            }
        }
    }
}
