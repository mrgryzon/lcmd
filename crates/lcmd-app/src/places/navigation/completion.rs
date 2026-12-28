use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{CancelToken, Location, NameOrder, Side, Vfs, VfsError};

use super::{CompletionState, fit_popup_width, path_label, popup_scroller, resolve_path};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// The directory to list and the name prefix to match when completing `text`.
///
/// Everything up to the last `/` names the directory and the rest is the
/// prefix, so `/` and `/home/user/` list the whole directory and `/home/us`
/// filters `/home`. The text is split rather than parsed as a path because
/// path parsing drops a trailing `.`, which would turn `dir/.` (asking for
/// hidden names) into a completion of `dir` itself.
pub(super) fn completion_query(text: &str, current: &Location) -> (PathBuf, String) {
    // Windows paths may be typed with either separator.
    let separator = if cfg!(windows) {
        text.rfind(['/', '\\'])
    } else {
        text.rfind('/')
    };
    if let Some(index) = separator {
        let (directory, prefix) = text.split_at(index);
        return (
            resolve_path(&format!("{directory}/"), current),
            prefix[1..].to_owned(),
        );
    }
    if text == "~" {
        let home = glib::home_dir();
        let name = home
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parent = home.parent().unwrap_or(Path::new("/")).to_path_buf();
        return (parent, name);
    }
    (resolve_path("", current), text.to_owned())
}

/// Lists the completions of the entry's current text again.
pub(super) type RefreshCompletion = Rc<dyn Fn(&gtk::Entry)>;

#[allow(clippy::too_many_lines)]
pub(super) fn install_completion(
    entry: &gtk::Entry,
    window: &LcmdWindow,
    side: Side,
    state: &Rc<CompletionState>,
) -> (gtk::Popover, gtk::ListBox, RefreshCompletion) {
    let popover = gtk::Popover::new();
    popover.set_parent(entry);
    popover.set_autohide(false);
    // A drop-down list right under the entry: an arrow would only add an
    // empty strip above the first row.
    popover.set_has_arrow(false);
    popover.set_can_focus(false);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    // Menu-like rows on the popover background instead of a boxed list.
    list.add_css_class("navigation-sidebar");
    let scroll = popup_scroller(300);
    scroll.set_child(Some(&list));
    popover.set_child(Some(&scroll));
    let entry_copy = entry.downgrade();
    list.connect_row_activated(move |_, row| {
        if let (Some(entry), Some(label)) = (
            entry_copy.upgrade(),
            row.child().and_downcast::<gtk::Label>(),
        ) {
            entry.set_text(&label.text());
            entry.emit_activate();
        }
    });
    let weak = window.downgrade();
    let completion = popover.clone();
    let list_copy = list.clone();
    let state = Rc::clone(state);
    let refresh = Rc::new(move |entry: &gtk::Entry| {
        state.clear_reason(entry);
        state.generation.set(state.generation.get().wrapping_add(1));
        let requested = state.generation.get();
        completion.popdown();
        if state.setting_text.get() {
            return;
        }
        let Some(window) = weak.upgrade() else { return };
        let text = entry.text().to_string();
        let focused = gtk::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|focus| focus == *entry || focus.is_ancestor(entry));
        if !focused {
            return;
        }
        if text.contains("://")
            || matches!(window.location(side), Location::Remote { .. })
                && !Path::new(&text).has_root()
                && !text.starts_with('~')
        {
            return;
        }
        if matches!(window.location(side), Location::Archive { .. })
            && (text.contains('!') || !Path::new(&text).has_root())
        {
            return;
        }
        let (parent, prefix) = completion_query(&text, &window.location(side));
        let show_hidden = window.show_hidden(side);
        let (sender, receiver) = std::sync::mpsc::channel();
        // In administrator mode the helper lists the folder.
        let helper = window.registry().elevation();
        let cancel = CancelToken::default();
        let worker_cancel = cancel.clone();
        std::thread::spawn(move || {
            let found = match helper {
                Some(helper) => {
                    vfs_completions(&*helper, &parent, &prefix, show_hidden, &worker_cancel)
                }
                None => directory_completions(&parent, &prefix, show_hidden),
            };
            if sender.send(found).is_err() {
                // The entry changed or was destroyed, cancelling this request.
            }
        });
        let entry = entry.clone();
        let popover = completion.clone();
        let list = list_copy.clone();
        let state = Rc::clone(&state);
        let weak = weak.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if state.generation.get() != requested || entry.text() != text {
                cancel.cancel();
                return glib::ControlFlow::Break;
            }
            match receiver.try_recv() {
                Ok(Ok(paths)) => {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    for path in paths {
                        let text = path.to_string_lossy();
                        let label = path_label(&text);
                        label.set_tooltip_text(Some(&text));
                        list.append(&label);
                    }
                    if list.first_child().is_some()
                        && weak.upgrade().is_some_and(|window| {
                            gtk::prelude::GtkWindowExt::focus(&window)
                                .is_some_and(|focus| focus == entry || focus.is_ancestor(&entry))
                        })
                    {
                        if let Some(scroll) = popover.child().and_downcast::<gtk::ScrolledWindow>()
                        {
                            fit_popup_width(&scroll, &entry);
                        }
                        popover.popup();
                    } else {
                        popover.popdown();
                    }
                    glib::ControlFlow::Break
                }
                Ok(Err(error)) => {
                    // A pasted path in quotes (or after spaces) is not wrong:
                    // Enter takes it (`typed_path`).
                    // A place inside an archive (`a.zip!folder`) is read by Enter.
                    if !text.starts_with(['"', '\''])
                        && !text.starts_with(char::is_whitespace)
                        && !text.contains('!')
                    {
                        entry.add_css_class("error");
                        entry.set_tooltip_text(Some(&error));
                    }
                    popover.popdown();
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    entry.add_css_class("error");
                    entry.set_tooltip_text(Some(&gettext("Folder completion worker disconnected")));
                    popover.popdown();
                    glib::ControlFlow::Break
                }
            }
        });
    });
    let on_change = Rc::clone(&refresh);
    entry.connect_changed(move |entry| on_change(entry));
    (popover, list, refresh)
}

/// Most rows a completion popup lists; typing more of a name narrows the rest.
///
/// Keeps building the popup cheap for very large directories such as
/// `/usr/lib`, whose listing itself runs on a worker thread.
pub(super) const MAX_COMPLETIONS: usize = 200;

/// Subdirectories of `parent` whose names start with `prefix`, for the path
/// entry's completion popup.
///
/// Completion runs on every keystroke, so it never reports problems with
/// individual entries: unreadable entries, broken or looping symlinks, special
/// files and entries that vanish while listing are skipped. Symlinks to
/// directories are offered. The only error is a `parent` that does not exist
/// or is not a directory, i.e. a typed directory prefix that cannot be
/// navigated to; an existing but unreadable `parent` just has nothing to offer.
///
/// Names match `prefix` case-insensitively, like the panel's quick filter.
/// Hidden names are offered when `show_hidden` is set (the panel's own hidden
/// filter) or when `prefix` starts with a dot. Visible names come first, then
/// hidden ones, each sorted case-insensitively. Names that are not valid UTF-8
/// are skipped because they cannot round-trip through the entry text.
pub(super) fn directory_completions(
    parent: &Path,
    prefix: &str,
    show_hidden: bool,
) -> Result<Vec<PathBuf>, String> {
    let read = match std::fs::read_dir(parent) {
        Ok(read) => read,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(unreadable(parent, &error));
        }
        Err(_) => return Ok(Vec::new()),
    };
    let include_hidden = show_hidden || prefix.starts_with('.');
    let prefix = prefix.to_lowercase();
    let matches = read
        .filter_map(Result::ok)
        .filter_map(|item| {
            let name = item.file_name().into_string().ok()?;
            let hidden = hidden_entry(&item, &name);
            let folded = name.to_lowercase();
            if !folded.starts_with(&prefix) || hidden && !include_hidden {
                return None;
            }
            // `file_type` comes from the directory listing itself; only
            // symlinks need a `stat` to see whether they lead to a directory.
            let file_type = item.file_type().ok()?;
            let path = item.path();
            let directory = file_type.is_dir()
                || file_type.is_symlink()
                    && std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_dir());
            directory.then_some((hidden, folded, name, path))
        })
        .collect::<Vec<_>>();
    Ok(first_matches(matches))
}

/// [`directory_completions`] as `vfs` (the administrator helper) lists
/// `parent`.
pub(super) fn vfs_completions(
    vfs: &dyn Vfs,
    parent: &Path,
    prefix: &str,
    show_hidden: bool,
    cancel: &CancelToken,
) -> Result<Vec<PathBuf>, String> {
    let include_hidden = show_hidden || prefix.starts_with('.');
    let prefix = prefix.to_lowercase();
    let mut matches = Vec::new();
    let listed = vfs.read_dir(&Location::local(parent), cancel, &mut |entries| {
        matches.extend(entries.into_iter().filter_map(|entry| {
            let name = entry.name.to_str()?.to_owned();
            let hidden = entry.attrs.hidden || name.starts_with('.');
            let folded = name.to_lowercase();
            if !entry.is_dir_like() || !folded.starts_with(&prefix) || hidden && !include_hidden {
                return None;
            }
            let path = parent.join(&name);
            Some((hidden, folded, name, path))
        }));
    });
    match listed {
        Err(missing) if missing.is_not_found() => Err(unreadable(
            parent,
            &std::io::Error::from(std::io::ErrorKind::NotFound),
        )),
        Err(VfsError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotADirectory => {
            Err(unreadable(parent, &source))
        }
        _ => Ok(first_matches(matches)),
    }
}

fn unreadable(parent: &Path, error: &std::io::Error) -> String {
    // Translators: {path} is a folder path, {error} the system error message.
    gettext("Could not read folder {path}: {error}")
        .fill(&[("path", &parent.display()), ("error", error)])
}

/// The paths of the first [`MAX_COMPLETIONS`] of `matches` (hidden, folded
/// name, name, path) in the order of the popup.
fn first_matches(mut matches: Vec<(bool, String, String, PathBuf)>) -> Vec<PathBuf> {
    let names = NameOrder::current();
    matches.sort_unstable_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| names.compare_names(&left.2, &right.2, true))
    });
    matches.truncate(MAX_COMPLETIONS);
    matches.into_iter().map(|(.., path)| path).collect()
}

/// Whether a directory entry is hidden by the platform's convention: a
/// leading dot, or on Windows the hidden attribute.
pub(super) fn hidden_entry(item: &std::fs::DirEntry, name: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let _ = name;
        item.metadata()
            .is_ok_and(|metadata| metadata.file_attributes() & 0x2 != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = item;
        name.starts_with('.')
    }
}
