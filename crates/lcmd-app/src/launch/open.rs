//! Turning command-line arguments and `FileManager1` URIs into panel
//! locations, and showing them in a window.
//!
//! Behaviour (also documented in `docs/guide/installing.md`):
//!
//! * A directory is opened as-is; a file opens its containing directory with
//!   the cursor on the file ("reveal").
//! * The command line also takes what else the path bar takes: `trash:///`,
//!   `admin:///`, a place inside an archive (`/a.zip!dir`), the name of a
//!   plugin's place and a path in quotes.
//! * `file://` URIs and plain (absolute or relative) paths are accepted.
//!   `sftp://`, `smb://`, `ftp://`, `dav(s)://` and `network://` URIs go
//!   through the GIO network support (mount dialog included).
//! * Cold start: the first location opens in the left panel, the second in the
//!   right panel, and any further ones become extra tabs of the right panel.
//! * Running instance: every location opens as a new tab of the active panel
//!   (or just moves the cursor if that tab already shows the directory), and
//!   the window is raised.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use gtk::prelude::*;
use lcmd_core::platform::quoted::unquoted;
use lcmd_core::{EntryKey, Location, Msg, Side};

use crate::i18n::{Fill, gettext};
use crate::places::navigation::{LOCAL_ANSWER, answer_within, typed_target};
use crate::window::LcmdWindow;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The directory to show.
    pub location: Location,
    /// A file inside `location` that should get the cursor.
    pub reveal: Option<PathBuf>,
    /// An address that is looked up as the path bar does once the window is
    /// there, and the folder it is relative to. `location` and `reveal` are
    /// what is shown until then.
    pub address: Option<(String, PathBuf)>,
}

impl Target {
    pub fn dir(path: impl Into<PathBuf>) -> Self {
        Self {
            location: Location::Local(path.into()),
            reveal: None,
            address: None,
        }
    }

    fn remote(uri: String) -> Self {
        Self {
            location: Location::Remote { uri },
            reveal: None,
            address: None,
        }
    }

    fn cursor(&self) -> Option<EntryKey> {
        let path = self.reveal.as_ref()?;
        Some(EntryKey {
            location: Location::Local(path.clone()),
            name: path.file_name()?.to_owned(),
        })
    }
}

/// How a command-line argument or URI names something, before touching the
/// file system.
#[derive(Debug, PartialEq, Eq)]
enum Parsed {
    Local(PathBuf),
    Remote(String),
}

fn lexical_absolute(path: &Path, cwd: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

fn uri_scheme(text: &str) -> Option<String> {
    let (scheme, rest) = text.split_once(':')?;
    let mut chars = scheme.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    // `a:b` is a perfectly good relative file name; only `scheme://` and
    // `file:` are taken as URIs.
    let uri = scheme.eq_ignore_ascii_case("file") || rest.starts_with("//");
    // On Windows `C://x` is a drive, not a scheme.
    let drive = cfg!(windows) && scheme.len() == 1;
    (valid && uri && !drive).then(|| scheme.to_ascii_lowercase())
}

fn parse_kind(arg: &OsStr, cwd: &Path) -> Result<Parsed, String> {
    let Some(text) = arg.to_str() else {
        return Ok(Parsed::Local(lexical_absolute(Path::new(arg), cwd)));
    };
    if text.is_empty() {
        return Err("empty path".into());
    }
    match uri_scheme(text).as_deref() {
        None => {
            let text = lcmd_core::platform::winpath::typed_path(text);
            let text = text.as_ref();
            let home_relative =
                text == "~" || text.starts_with("~/") || (cfg!(windows) && text.starts_with("~\\"));
            let expanded = if home_relative {
                let home = glib::home_dir();
                if text == "~" {
                    home
                } else {
                    home.join(&text[2..])
                }
            } else {
                PathBuf::from(text)
            };
            Ok(Parsed::Local(lexical_absolute(&expanded, cwd)))
        }
        Some("file") => {
            // `file:/path` is legal but g_filename_from_uri wants `file:///path`.
            let normalized = match text.get(5..) {
                Some(rest) if rest.starts_with('/') && !rest.starts_with("//") => {
                    format!("file://{rest}")
                }
                _ => text.to_owned(),
            };
            match glib::filename_from_uri(&normalized) {
                Ok((path, host)) => match host {
                    Some(host) if !host.is_empty() && host != "localhost" => {
                        Err(format!("{text}: remote file URI hosts are not supported"))
                    }
                    _ => Ok(Parsed::Local(lexical_absolute(&path, cwd))),
                },
                Err(error) => Err(format!("{text}: {error}")),
            }
        }
        Some(_)
            if crate::network::valid_location_uri(text)
                || crate::network::cloud::valid_uri(text)
                || lcmd_core::vfs::plugin::PluginPlace::parse(text).is_some() =>
        {
            Ok(Parsed::Remote(text.to_owned()))
        }
        Some(scheme) => Err(format!("{text}: unsupported URI scheme `{scheme}`")),
    }
}

/// With `force_parent`, an existing directory is revealed in its parent
/// (what `ShowItems` means) instead of being opened.
fn resolve_path(path: PathBuf, force_parent: bool) -> Result<Target, String> {
    let metadata = std::fs::metadata(&path)
        .map_err(|error| format!("{}: {}", path.display(), strip_os_code(&error.to_string())))?;
    if metadata.is_dir() && !force_parent {
        return Ok(Target::dir(path));
    }
    match path.parent() {
        Some(parent) => Ok(Target {
            location: Location::Local(parent.to_path_buf()),
            reveal: Some(path),
            address: None,
        }),
        None => Ok(Target::dir(path)),
    }
}

fn strip_os_code(text: &str) -> &str {
    text.split(" (os error").next().unwrap_or(text)
}

/// Parses one command-line argument (path or URI) relative to `cwd`: what
/// the path bar accepts.
pub fn parse_argument(arg: &OsStr, cwd: &Path) -> Result<Target, String> {
    let text = arg.to_str();
    // Not for `FileManager1`: other programs have no business asking for
    // administrator rights.
    if let Some(uri) = text.filter(|text| is_own_uri(text)) {
        return Ok(Target::remote(uri.to_owned()));
    }
    let error = match parse_kind(arg, cwd).and_then(|parsed| match parsed {
        Parsed::Local(path) => resolve_path(path, false),
        Parsed::Remote(uri) => Ok(Target::remote(uri)),
    }) {
        Ok(target) => return Ok(target),
        Err(error) => error,
    };
    let Some(text) = text else { return Err(error) };
    // Without the quotes, unless something is named with them.
    if let Some(plain) = unquoted(text)
        && let Ok(target) = parse_argument(OsStr::new(&plain), cwd)
    {
        return Ok(target);
    }
    address_target(text, cwd).ok_or(error)
}

/// The trash, or a folder opened with administrator rights.
fn is_own_uri(text: &str) -> bool {
    let location = Location::Remote {
        uri: text.to_owned(),
    };
    (text.starts_with("trash://") && lcmd_core::trash::is_trash(&location))
        || (lcmd_core::elevate::is_admin_uri(text) && lcmd_gio::admin::local_path(text).is_some())
}

/// `text` as an address that needs the window to be understood: a place inside
/// an archive, or `name:/folder` of a plugin's place.
fn address_target(text: &str, cwd: &Path) -> Option<Target> {
    if uri_scheme(text).is_some() {
        return None;
    }
    let address = Some((text.to_owned(), cwd.to_path_buf()));
    let archive = text.match_indices('!').find_map(|(index, _)| {
        match parse_kind(OsStr::new(&text[..index]), cwd) {
            Ok(Parsed::Local(path)) if path.is_file() => Some(path),
            _ => None,
        }
    });
    if let Some(archive) = archive {
        return Some(Target {
            location: Location::Local(archive.parent()?.to_path_buf()),
            reveal: Some(archive),
            address,
        });
    }
    let (name, path) = text.split_once(":/")?;
    let named = name.chars().count() >= 2 && !name.contains(['/', '\\']) && !path.starts_with('/');
    named.then(|| Target {
        address,
        ..Target::dir(glib::home_dir())
    })
}

/// Parses a `FileManager1` URI. `reveal` selects `ShowItems` semantics.
pub fn parse_uri(uri: &str, reveal: bool) -> Result<Target, String> {
    match parse_kind(OsStr::new(uri), Path::new("/"))? {
        Parsed::Local(path) => resolve_path(path, reveal),
        Parsed::Remote(uri) => Ok(Target::remote(uri)),
    }
}

/// The locations requested for a fresh start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Initial {
    pub left: Option<Target>,
    pub right: Option<Target>,
    pub extra: Vec<Target>,
}

impl Initial {
    pub fn is_empty(&self) -> bool {
        self.left.is_none() && self.right.is_none() && self.extra.is_empty()
    }

    /// `--left`/`--right` claim their panel; positional targets fill the
    /// remaining panels in order, then become extra tabs.
    pub fn assign(left: Option<Target>, right: Option<Target>, positional: Vec<Target>) -> Self {
        let mut rest = positional.into_iter();
        let left = left.or_else(|| rest.next());
        let right = right.or_else(|| rest.next());
        Self {
            left,
            right,
            extra: rest.collect(),
        }
    }

    /// All targets in the order they were given.
    pub fn all(&self) -> Vec<Target> {
        self.left
            .iter()
            .chain(&self.right)
            .chain(&self.extra)
            .cloned()
            .collect()
    }

    /// The panel that should be active after a cold start.
    pub fn active_side(&self) -> Option<Side> {
        if self.left.is_some() {
            Some(Side::Left)
        } else if self.right.is_some() {
            Some(Side::Right)
        } else {
            None
        }
    }
}

fn open_target(window: &LcmdWindow, target: &Target, new_tab: bool) {
    if let Some((text, cwd)) = &target.address {
        open_address(window, text, cwd, new_tab);
        return;
    }
    match &target.location {
        Location::Remote { uri } if !lcmd_core::trash::is_trash(&target.location) => {
            if let Some(path) = lcmd_gio::admin::local_path(uri) {
                open_as_administrator(window, path);
                return;
            }
            if crate::plugins::places::is_place(&target.location) {
                crate::plugins::places::open(window, window.active(), &target.location);
            } else if crate::network::cloud::valid_uri(uri) {
                crate::network::cloud::open_uri(window, window.active(), uri);
            } else if crate::network::valid_uri(uri) {
                crate::network::present(window, window.active(), Some(uri));
            } else {
                crate::network::navigate_to(window, window.active(), uri);
            }
        }
        location => {
            let same = window.location(window.active()) == *location;
            window.dispatch(Msg::OpenAt {
                location: location.clone(),
                cursor: target.cursor(),
                new_tab: new_tab && !same,
            });
        }
    }
}

/// Looks `text` up as Enter in the path bar does, off the main thread when the
/// answer takes long, and shows it in the panel that is active now.
fn open_address(window: &LcmdWindow, text: &str, cwd: &Path, new_tab: bool) {
    let side = window.active();
    let registry = window.registry();
    let current = Location::local(cwd);
    let wanted = text.to_owned();
    let lookup = move || typed_target(&registry, &wanted, &current);
    let text = text.to_owned();
    let weak = window.downgrade();
    answer_within(LOCAL_ANSWER, lookup, move |found| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Some((folder, file)) = found else {
            // Translators: {path} is an address given on the command line.
            let message =
                gettext("No accessible file or folder at {path}").fill(&[("path", &text)]);
            window.notify(
                crate::window::notice::Notice::new(message)
                    .high()
                    .timeout(8),
            );
            return;
        };
        if crate::plugins::places::is_place(&folder) {
            crate::plugins::places::open(&window, side, &folder);
            return;
        }
        let active = window.active();
        window.dispatch(Msg::SwitchActiveTo(side));
        let same = window.location(side) == folder;
        window.dispatch(Msg::OpenAt {
            location: folder,
            cursor: None,
            new_tab: new_tab && !same,
        });
        if let Some(file) = file {
            window.select_location_when_loaded(side, file);
        }
        // A late answer must not move the focus to the other panel.
        window.dispatch(Msg::SwitchActiveTo(active));
    });
}

/// An `admin:` location: the folder, or the folder of the file, as
/// administrator.
fn open_as_administrator(window: &LcmdWindow, path: PathBuf) {
    if !crate::elevate::available() {
        let message = gettext("Opening locations as administrator is not available");
        window.notify(
            crate::window::notice::Notice::new(message)
                .high()
                .timeout(8),
        );
        return;
    }
    let side = window.active();
    let weak = window.downgrade();
    let asked = path.clone();
    let lookup = move || std::fs::metadata(&asked).is_ok_and(|metadata| !metadata.is_dir());
    answer_within(LOCAL_ANSWER, lookup, move |is_file| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let select = is_file.then(|| Location::Local(path.clone()));
        let location = select
            .as_ref()
            .and_then(lcmd_core::parent_location)
            .unwrap_or(Location::Local(path));
        let target = crate::elevate::Target { location, select };
        crate::elevate::open(&window, side, &target);
    });
}

fn focus_active(window: &LcmdWindow) {
    window.present();
    window.panel(window.active()).view().grab_focus();
}

/// Applies the extra work of a cold start once the window exists. The panels'
/// initial locations were already set from the plain directories.
pub fn apply_cold(window: &LcmdWindow, initial: &Initial) {
    for (side, target) in [(Side::Left, &initial.left), (Side::Right, &initial.right)] {
        if let Some(target) = target
            && (target.reveal.is_some()
                || target.address.is_some()
                || matches!(target.location, Location::Remote { .. }))
        {
            window.dispatch(Msg::SwitchActiveTo(side));
            open_target(window, target, false);
        }
    }
    if !initial.extra.is_empty() {
        window.dispatch(Msg::SwitchActiveTo(Side::Right));
        for target in &initial.extra {
            open_target(window, target, true);
        }
    }
    if let Some(side) = initial.active_side() {
        window.dispatch(Msg::SwitchActiveTo(side));
        // The keyboard focus goes with it: the session may have left it in
        // the other panel.
        focus_active(window);
    }
}

/// Shows the targets in an already-running window (new tabs in the active panel).
pub fn open_in_running(window: &LcmdWindow, targets: &[Target]) {
    for target in targets {
        open_target(window, target, true);
    }
    focus_active(window);
}

/// `ShowItemProperties`: reveal the first item, then open its properties once
/// the listing has put the cursor on it.
pub fn show_properties(window: &LcmdWindow, target: &Target) {
    open_target(window, target, true);
    focus_active(window);
    let Some(wanted) = target.cursor() else {
        return;
    };
    let weak = window.downgrade();
    let mut attempts = 0;
    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        attempts += 1;
        let Some(window) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let state = window.state_snapshot();
        let tab = state.active_tab();
        if tab.cursor.as_ref() == Some(&wanted)
            && tab.listing.complete
            && tab.listing.entries.iter().any(|e| e.key() == wanted)
        {
            window.interactions().activate("context-properties");
            return glib::ControlFlow::Break;
        }
        if attempts > 50 {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    fn file_uri(path: &Path) -> String {
        gio::File::for_path(path).uri().to_string()
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("lcmd-open-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("dir one")).unwrap();
            std::fs::write(root.join("dir one/file.txt"), b"x").unwrap();
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn absolute_paths_are_cleaned_lexically() {
        let cwd = Path::new("/home/u");
        assert_eq!(
            lexical_absolute(Path::new("a/./b/../c"), cwd),
            Path::new("/home/u/a/c")
        );
        assert_eq!(lexical_absolute(Path::new("/x/y/"), cwd), Path::new("/x/y"));
        assert_eq!(lexical_absolute(Path::new("../.."), cwd), Path::new("/"));
        assert_eq!(
            lexical_absolute(Path::new("../../../.."), cwd),
            Path::new("/")
        );
    }

    #[cfg(unix)]
    #[test]
    fn classifies_paths_and_uris() {
        let cwd = Path::new("/work");
        let kind = |text: &str| parse_kind(OsStr::new(text), cwd);
        assert_eq!(
            kind("rel/dir").unwrap(),
            Parsed::Local("/work/rel/dir".into())
        );
        assert_eq!(kind("/abs").unwrap(), Parsed::Local("/abs".into()));
        assert_eq!(kind("a:b").unwrap(), Parsed::Local("/work/a:b".into()));
        assert_eq!(
            kind("file:///tmp/a%20b").unwrap(),
            Parsed::Local("/tmp/a b".into())
        );
        assert_eq!(kind("file:/tmp/x").unwrap(), Parsed::Local("/tmp/x".into()));
        assert_eq!(
            kind("file://localhost/tmp/x").unwrap(),
            Parsed::Local("/tmp/x".into())
        );
        assert!(kind("file://otherhost/tmp/x").is_err());
        remote_uris_are_classified();
    }

    /// The Windows spellings: drive letters, UNC and verbatim paths and
    /// `file:///C:/...` URIs.
    #[cfg(windows)]
    #[test]
    fn classifies_windows_paths_and_uris() {
        let cwd = Path::new(r"C:\work");
        let kind = |text: &str| parse_kind(OsStr::new(text), cwd);
        let local = |text: &str| Parsed::Local(PathBuf::from(text));
        assert_eq!(kind(r"rel\dir").unwrap(), local(r"C:\work\rel\dir"));
        assert_eq!(kind("rel/dir").unwrap(), local(r"C:\work\rel\dir"));
        assert_eq!(kind(r"D:\abs").unwrap(), local(r"D:\abs"));
        assert_eq!(kind("d:/abs/x").unwrap(), local(r"d:\abs\x"));
        assert_eq!(
            kind(r"\\server\share\x").unwrap(),
            local(r"\\server\share\x")
        );
        assert_eq!(kind(r"\\?\C:\long").unwrap(), local(r"C:\long"));
        assert_eq!(kind("file:///C:/tmp/a%20b").unwrap(), local(r"C:\tmp\a b"));
        assert_eq!(
            kind("file://localhost/C:/tmp/x").unwrap(),
            local(r"C:\tmp\x")
        );
        assert!(kind("file://otherhost/C:/tmp/x").is_err());
        // The Explorer menu entry of the installer passes "%V\.", so that a
        // drive root does not escape the closing quote.
        assert_eq!(kind(r"C:\\.").unwrap(), local("C:\\"));
        assert_eq!(kind(r"C:\dir one\.").unwrap(), local(r"C:\dir one"));
        assert_eq!(
            kind(r"\\server\share\.").unwrap(),
            local(r"\\server\share\")
        );
        remote_uris_are_classified();
    }

    fn remote_uris_are_classified() {
        let kind = |text: &str| parse_kind(OsStr::new(text), Path::new("/work"));
        assert_eq!(
            kind("sftp://host/home").unwrap(),
            Parsed::Remote("sftp://host/home".into())
        );
        assert_eq!(
            kind("smb://server/share").unwrap(),
            Parsed::Remote("smb://server/share".into())
        );
        assert_eq!(
            kind("network:///").unwrap(),
            Parsed::Remote("network:///".into())
        );
        // Only the command line takes it (`parse_argument`).
        assert!(kind("trash:///").is_err());
        assert!(kind("").is_err());
    }

    #[test]
    fn directory_opens_and_file_reveals_in_parent() {
        let fixture = Fixture::new("resolve");
        let root = &fixture.0;
        let dir = parse_argument(root.join("dir one").as_os_str(), Path::new("/")).unwrap();
        assert_eq!(dir, Target::dir(root.join("dir one")));

        let file = parse_argument(OsStr::new("dir one/file.txt"), root).unwrap();
        assert_eq!(file.location, Location::local(root.join("dir one")));
        assert_eq!(file.reveal, Some(root.join("dir one/file.txt")));
        let key = file.cursor().unwrap();
        assert_eq!(key.name, "file.txt");
        assert_eq!(key.location, Location::local(root.join("dir one/file.txt")));

        let uri = file_uri(&root.join("dir one/file.txt"));
        assert_eq!(parse_uri(&uri, false).unwrap(), file);
        assert!(parse_argument(OsStr::new("missing"), root).is_err());
    }

    #[test]
    fn show_items_reveals_directories_in_their_parent() {
        let fixture = Fixture::new("reveal");
        let root = &fixture.0;
        let uri = file_uri(&root.join("dir one"));
        let folder = parse_uri(&uri, false).unwrap();
        assert_eq!(folder, Target::dir(root.join("dir one")));
        let item = parse_uri(&uri, true).unwrap();
        assert_eq!(item.location, Location::local(root));
        assert_eq!(item.reveal, Some(root.join("dir one")));
        let top = root.ancestors().last().unwrap();
        assert_eq!(parse_uri(&file_uri(top), true).unwrap(), Target::dir(top));
    }

    #[test]
    fn remote_uris_open_without_touching_the_file_system() {
        let target = parse_uri("sftp://example.invalid/srv", false).unwrap();
        assert_eq!(
            target.location,
            Location::Remote {
                uri: "sftp://example.invalid/srv".into()
            }
        );
        assert_eq!(target.reveal, None);
    }

    #[cfg(unix)]
    #[test]
    fn the_command_line_takes_what_the_path_bar_takes() {
        let fixture = Fixture::new("pathbar");
        let root = &fixture.0;
        std::fs::write(root.join("box.zip"), b"x").unwrap();
        let parse = |text: &str| parse_argument(OsStr::new(text), root);
        assert_eq!(
            parse("trash:///").unwrap(),
            Target::remote("trash:///".into())
        );
        // Other programs get neither over D-Bus.
        assert!(parse_uri("trash:///", false).is_err());
        assert!(parse_uri("admin:///etc", false).is_err());
        assert!(parse("admin:///etc").is_ok());
        assert_eq!(
            parse("'dir one'").unwrap(),
            Target::dir(root.join("dir one"))
        );
        let inside = parse("box.zip!dir").unwrap();
        assert_eq!(inside.location, Location::local(root));
        assert_eq!(inside.reveal, Some(root.join("box.zip")));
        assert_eq!(inside.address, Some(("box.zip!dir".into(), root.clone())));
        assert!(parse("saved:/folder").unwrap().address.is_some());
        assert!(parse("none.zip!dir").is_err());
        assert!(parse("missing").is_err());
    }

    #[test]
    fn panels_are_assigned_in_order_with_extra_tabs() {
        let t = |name: &str| Target::dir(format!("/{name}"));
        let one = Initial::assign(None, None, vec![t("a")]);
        assert_eq!((one.left.clone(), one.right.clone()), (Some(t("a")), None));
        assert_eq!(one.active_side(), Some(Side::Left));

        let many = Initial::assign(None, None, vec![t("a"), t("b"), t("c"), t("d")]);
        assert_eq!(many.left, Some(t("a")));
        assert_eq!(many.right, Some(t("b")));
        assert_eq!(many.extra, vec![t("c"), t("d")]);
        assert_eq!(many.all().len(), 4);

        let flagged = Initial::assign(None, Some(t("r")), vec![t("a"), t("b")]);
        assert_eq!(flagged.left, Some(t("a")));
        assert_eq!(flagged.right, Some(t("r")));
        assert_eq!(flagged.extra, vec![t("b")]);

        let right_only = Initial::assign(None, Some(t("r")), Vec::new());
        assert_eq!(right_only.active_side(), Some(Side::Right));
        assert!(Initial::default().is_empty());
    }
}
