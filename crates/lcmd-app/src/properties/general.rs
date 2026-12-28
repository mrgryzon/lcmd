//! The General page: name, type, location, size, dates and the link target.

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::plural::{plural, plural_len};
use lcmd_core::property::keys;
use lcmd_core::{CancelToken, DirectorySize, Entry, EntryKind, VfsError, calculate_directory_size};
use libadwaita as adw;

use crate::i18n::{Fill, gettext, ngettext, pgettext};
use crate::places::navigation::{LOCAL_ANSWER, answer_within};

use super::{Context, column, group, info_row, page, spawn};

/// "Folder", "File", "Symbolic link" for one item; the counts for several.
pub(super) fn kind_summary(ctx: &Context) -> String {
    let entries = ctx.entries.borrow();
    if let [entry] = entries.as_slice() {
        return kind_of(entry);
    }
    let folders = entries.iter().filter(|entry| entry.is_dir()).count();
    let files = entries.len() - folders;
    match (files, folders) {
        (0, folders) => plural_len(folders, "1 folder", "{n} folders"),
        (files, 0) => plural_len(files, "1 file", "{n} files"),
        (files, folders) => {
            let files = plural_len(files, "1 file", "{n} files");
            let folders = plural_len(folders, "1 folder", "{n} folders");
            // Translators: the contents of a selection; {files} and {folders} are
            // counts such as "3 files" and "2 folders".
            gettext("{files}, {folders}").fill(&[("files", &files), ("folders", &folders)])
        }
    }
}

fn kind_of(entry: &Entry) -> String {
    match entry.kind {
        EntryKind::Symlink { .. } if entry.is_dir_like() => gettext("Link to a folder"),
        EntryKind::File => gettext("File"),
        EntryKind::Dir => gettext("Folder"),
        EntryKind::Symlink { .. } => gettext("Symbolic link"),
        EntryKind::Special => gettext("Special file"),
    }
}

/// The content type of the item; of a symbolic link that of what it leads to,
/// whose name is `followed` when that is known. A broken link has none.
fn mime_of(entry: &Entry, followed: Option<&OsStr>) -> Option<String> {
    if entry.is_broken_link() {
        return None;
    }
    // What a listing says about the link itself is of no use.
    let listed = entry
        .content_type
        .clone()
        .filter(|content_type| content_type != "inode/symlink");
    Some(listed.unwrap_or_else(|| {
        if entry.is_dir_like() {
            return "inode/directory".to_owned();
        }
        let name = match &entry.kind {
            EntryKind::Symlink { target, .. } => followed
                .or_else(|| Path::new(target).file_name())
                .unwrap_or(&entry.name),
            _ => &entry.name,
        };
        gio::content_type_guess(Some(name), None).0.to_string()
    }))
}

/// The name of the file at the end of a local link to a file (a link may lead
/// to another link). Not waited for longer than a path typed is.
fn followed_name(entry: &Entry) -> Option<OsString> {
    let lcmd_core::Location::Local(path) = &entry.location else {
        return None;
    };
    if !entry.is_link() || entry.is_broken_link() || entry.is_dir_like() {
        return None;
    }
    let path = path.clone();
    let name = Rc::new(RefCell::new(None));
    let found = Rc::clone(&name);
    answer_within(
        LOCAL_ANSWER,
        move || std::fs::canonicalize(path).ok(),
        move |target| {
            *found.borrow_mut() = target.and_then(|target| target.file_name().map(OsStr::to_owned));
        },
    );
    name.take()
}

fn time_text(time: Option<std::time::SystemTime>) -> String {
    time.and_then(crate::appearance::date_format::format_system_time)
        .unwrap_or_else(|| gettext("Unknown"))
}

/// The Comment row: the comment of the item (the one all items share), with a
/// button that opens the same dialog as "Edit comment…".
fn comment_row(ctx: &Rc<Context>, window: &crate::window::LcmdWindow) -> adw::ActionRow {
    let current =
        crate::tools::comments_ui::properties_comment(window, ctx.side, &ctx.entries.borrow());
    let row = adw::ActionRow::new();
    row.set_title(&pgettext("properties row", "Comment"));
    row.set_use_markup(false);
    row.set_widget_name("properties-comment");
    row.add_css_class("property");
    let show = {
        let row = row.downgrade();
        move |text: Option<String>| {
            if let Some(row) = row.upgrade() {
                if let Some(text) = text {
                    row.set_subtitle(&text);
                    row.remove_css_class("dim-label");
                } else {
                    row.set_subtitle(&gettext("No comment"));
                    row.add_css_class("dim-label");
                }
            }
        }
    };
    show(current);
    let edit = gtk::Button::from_icon_name("document-edit-symbolic");
    edit.set_widget_name("properties-comment-edit");
    edit.set_tooltip_text(Some(&gettext("Edit comment…")));
    edit.set_valign(gtk::Align::Center);
    edit.add_css_class("flat");
    {
        let ctx = ctx.clone();
        let show: Rc<dyn Fn(Option<String>)> = Rc::new(show);
        edit.connect_clicked(move |_| {
            let Some(window) = ctx.window.upgrade() else {
                return;
            };
            let entries: Vec<std::sync::Arc<Entry>> = ctx
                .entries
                .borrow()
                .iter()
                .cloned()
                .map(std::sync::Arc::new)
                .collect();
            window.edit_comment_for(ctx.side, entries, Some(show.clone()));
        });
    }
    row.add_suffix(&edit);
    row.set_activatable_widget(Some(&edit));
    row
}

/// Builds the page. `renamed` runs after the name row renamed the item.
#[allow(clippy::too_many_lines)]
pub(super) fn build(ctx: &Rc<Context>, renamed: impl Fn() + 'static) -> gtk::ScrolledWindow {
    let column = column();
    column.set_widget_name("properties-general");
    let entries = ctx.entries.borrow().clone();
    let first = entries[0].clone();
    let single = entries.len() == 1;
    let followed = followed_name(&first);
    let content_type = mime_of(&first, followed.as_deref());

    // Icon and name.
    let header = gtk::Box::new(gtk::Orientation::Vertical, 8);
    header.set_halign(gtk::Align::Center);
    let icon = gtk::Image::new();
    icon.set_pixel_size(64);
    if single {
        crate::appearance::theming::set_entry_icon(
            &icon,
            &crate::panel::entry_object::file_icon_with_fallbacks(
                content_type.as_deref().unwrap_or("inode/symlink"),
                &first.name.to_string_lossy(),
            ),
            &first,
        );
    } else {
        icon.set_icon_name(Some("edit-select-all-symbolic"));
    }
    icon.set_widget_name("properties-icon");
    crate::a11y::hide(&icon);
    header.append(&icon);
    column.append(&header);

    let item = group("", None);
    if single {
        let name = adw::EntryRow::new();
        name.set_title(&pgettext("properties row", "Name"));
        name.set_widget_name("properties-name");
        name.set_text(&first.name.to_string_lossy());
        name.set_show_apply_button(true);
        let denial = ctx
            .window
            .upgrade()
            .and_then(|window| window.action_denial("context-rename").map(|d| d.reason));
        if let Some(reason) = denial {
            name.set_sensitive(false);
            name.set_tooltip_text(Some(&reason));
        }
        {
            let ctx = ctx.clone();
            let name_weak = name.downgrade();
            name.connect_changed(move |row| {
                let current = ctx.first().name.to_string_lossy().into_owned();
                ctx.name_pending.set(row.text() != current);
                let _ = &name_weak;
                ctx.changed();
            });
        }
        {
            let ctx = ctx.clone();
            let renamed = Rc::new(renamed);
            name.connect_apply(move |row| {
                let text = row.text().to_string();
                let entry = ctx.first();
                if text == entry.name.to_string_lossy() {
                    return;
                }
                let Some(window) = ctx.window.upgrade() else {
                    return;
                };
                // The dialog keeps the old name until the item has the new
                // one: what else it applies must never reach another item.
                row.set_text(&entry.name.to_string_lossy());
                let Ok(destination) = lcmd_core::rename_sibling(&entry.location, &text) else {
                    window
                        .operations()
                        .rename_entry(ctx.side, &entry, &text, false);
                    return;
                };
                let done = {
                    let ctx = ctx.clone();
                    let renamed = renamed.clone();
                    let row = row.downgrade();
                    let text = text.clone();
                    Box::new(move || {
                        {
                            let mut entries = ctx.entries.borrow_mut();
                            entries[0].name = text.clone().into();
                            entries[0].location = destination;
                        }
                        if let Some(row) = row.upgrade() {
                            row.set_text(&text);
                        }
                        ctx.changed();
                        renamed();
                    })
                };
                window
                    .operations()
                    .rename_for_editor(ctx.side, &entry, &text, done);
            });
        }
        item.add(&name);
    } else {
        item.add(&info_row(&gettext("Selection"), &kind_summary(ctx)));
    }
    item.add(&info_row(
        &pgettext("properties row", "Type"),
        &type_text(&entries),
    ));
    if single
        && let Some(mime) = content_type
            .as_deref()
            .and_then(crate::file_types::mime_type)
    {
        item.add(&info_row(&gettext("MIME type"), &mime));
    }
    let location = info_row(&gettext("Location"), &location_text(&entries));
    location.set_widget_name("properties-location");
    let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
    copy.set_tooltip_text(Some(&gettext("Copy the location")));
    copy.set_valign(gtk::Align::Center);
    copy.add_css_class("flat");
    {
        let ctx = ctx.clone();
        copy.connect_clicked(move |button| {
            let text = location_text(&ctx.entries.borrow());
            button.clipboard().set_text(&text);
        });
    }
    location.add_suffix(&copy);
    item.add(&location);
    if single && let EntryKind::Symlink { target, broken, .. } = &first.kind {
        let text = if *broken {
            // Translators: {target} is the path a symbolic link points to, which does not exist.
            gettext("{target} (broken)").fill(&[("target", &target.to_string_lossy())])
        } else {
            target.to_string_lossy().into_owned()
        };
        item.add(&info_row(&gettext("Link target"), &text));
    }
    if single
        && let Some(special) = first
            .property(lcmd_core::vfs::archive::keys::SPECIAL)
            .and_then(|value| value.as_text().map(str::to_owned))
    {
        // Translators: a row of the properties of a device, named pipe or
        // socket of a disk image; the value says which, e.g. "Character device 1:3".
        let row = info_row(&gettext("Special file"), &special);
        row.set_widget_name("properties-special");
        item.add(&row);
    }
    if single
        && let Some(reparse) = first
            .property(lcmd_core::vfs::archive::keys::REPARSE_POINT)
            .and_then(|value| value.as_text().map(str::to_owned))
    {
        // Translators: a row of the properties of a file of an NTFS volume;
        // the value says what its reparse point makes of it, e.g. "Cloud
        // file, online-only: data not on this disk".
        let row = info_row(&gettext("Reparse point"), &reparse);
        row.set_widget_name("properties-reparse");
        item.add(&row);
    }
    if single
        && let Some(stored) = first
            .property(lcmd_core::vfs::archive::keys::STORED_NAME)
            .and_then(|value| value.as_text().map(str::to_owned))
    {
        // Translators: a row of the properties of an archive member shown
        // under another name to be safe; the value is the name stored in the
        // archive, such as "../../etc/passwd".
        let row = info_row(&gettext("Name in archive"), &stored);
        row.set_widget_name("properties-stored-name");
        item.add(&row);
    }
    if single
        && !first.is_dir_like()
        && let Some(content_type) = &content_type
        && let Some(app) = lcmd_gio::GioPlatform::default_app(content_type)
        && !opens_by_itself(
            &first.name.to_string_lossy(),
            &app.display_name(),
            app.executable().as_deref(),
            cfg!(windows),
        )
    {
        item.add(&info_row(&gettext("Opens with"), &app.display_name()));
    }
    if let Some(window) = ctx.window.upgrade()
        && window.comment_denial().is_none()
    {
        item.add(&comment_row(ctx, &window));
    }
    column.append(&item);

    column.append(&size_group(ctx, &entries));

    let dates = group(&gettext("Dates"), None);
    if single {
        let modified = info_row(&gettext("Modified"), &time_text(first.modified));
        modified.set_widget_name("properties-modified");
        dates.add(&modified);
        let accessed = info_row(&gettext("Accessed"), &time_text(accessed_of(&first)));
        accessed.set_widget_name("properties-accessed");
        dates.add(&accessed);
        let created = info_row(&gettext("Created"), &time_text(first.created));
        created.set_widget_name("properties-created");
        dates.add(&created);
        // Only where the file system keeps it (Unix and NTFS volumes, not
        // FAT): the last change of the file's metadata, not of its data.
        if let Some(changed) = first
            .property(keys::UNIX_CTIME)
            .and_then(|value| value.as_time())
        {
            let row = info_row(
                // Translators: the time a file's metadata (owner, permissions,
                // name…) last changed, as opposed to its content ("Modified").
                &pgettext("properties row", "Changed"),
                &time_text(Some(changed)),
            );
            row.set_widget_name("properties-changed");
            dates.add(&row);
        }
        column.append(&dates);
    }
    if single
        && first.kind == EntryKind::File
        && matches!(first.location, lcmd_core::Location::Archive { .. })
    {
        let (xattrs, streams) = extended_groups(ctx, &first);
        column.append(&xattrs);
        column.append(&streams);
    }

    page(&column)
}

/// The extended attributes (ext, Btrfs) and the named streams (NTFS) of a
/// file in a disk image volume, read on a worker thread; each group stays
/// hidden when there are none.
fn extended_groups(
    ctx: &Rc<Context>,
    entry: &Entry,
) -> (adw::PreferencesGroup, adw::PreferencesGroup) {
    let xattrs = group(&gettext("Extended attributes"), None);
    xattrs.set_widget_name("properties-xattrs");
    xattrs.set_visible(false);
    let streams = group(
        // Translators: a group of the properties of a file of an NTFS volume:
        // its alternate data streams, such as Zone.Identifier.
        &gettext("Named streams"),
        None,
    );
    streams.set_widget_name("properties-streams");
    streams.set_visible(false);
    let Some(window) = ctx.window.upgrade() else {
        return (xattrs, streams);
    };
    let archives = window.registry().archives();
    let location = entry.location.clone();
    let cancel = ctx.cancel.clone();
    let shown = xattrs.clone();
    let shown_streams = streams.clone();
    let ctx = ctx.clone();
    spawn(
        move || archives.extended(&location, &cancel),
        move |result| {
            let Ok(extended) = result else {
                return;
            };
            for xattr in extended.xattrs() {
                let value = lcmd_core::vfs::archive::vdisk::xattr_text(&xattr.name, &xattr.value)
                    .unwrap_or_else(|| {
                        // Translators: the value of an extended attribute that
                        // is not text; {size} is its size, e.g. "24 bytes".
                        gettext("Binary data, {size}")
                            .fill(&[("size", &ctx.format_size(xattr.value.len() as u64))])
                    });
                let row = info_row(&xattr.name, &value);
                row.set_widget_name("properties-xattr");
                // Values may be long (up to 64 KiB): a few lines, ellipsized.
                row.set_subtitle_lines(4);
                shown.add(&row);
            }
            let omitted_xattrs = extended.omitted_xattr_count();
            if omitted_xattrs > 0 {
                let text = ngettext(
                    // Translators: under the extended attributes of a file of
                    // a disk image that has more than lcmd shows (or several
                    // of one name); {count} is how many are left out.
                    "{count} more extended attribute is left out (Unpack skips it)",
                    "{count} more extended attributes are left out (Unpack skips them)",
                    omitted_xattrs as u64,
                )
                .fill(&[("count", &omitted_xattrs)]);
                shown.set_description(Some(&text));
            }
            shown.set_visible(!extended.xattrs().is_empty() || omitted_xattrs > 0);
            for stream in extended.streams() {
                let row = info_row(&stream.name, &ctx.format_size(stream.size));
                row.set_widget_name("properties-stream");
                shown_streams.add(&row);
            }
            let omitted = extended.omitted_count();
            if omitted > 0 {
                let text = ngettext(
                    // Translators: under the named streams of a file of an
                    // NTFS volume that has more than lcmd shows (or several
                    // of one name); {count} is how many are left out.
                    "{count} more stream is left out (Unpack skips it)",
                    "{count} more streams are left out (Unpack skips them)",
                    omitted as u64,
                )
                .fill(&[("count", &omitted)]);
                shown_streams.set_description(Some(&text));
            }
            shown_streams.set_visible(!extended.streams().is_empty() || omitted > 0);
        },
    );
    (xattrs, streams)
}

fn accessed_of(entry: &Entry) -> Option<std::time::SystemTime> {
    entry
        .property(keys::ACCESSED)
        .and_then(|value| value.as_time())
}

fn type_text(entries: &[Entry]) -> String {
    let kinds: std::collections::BTreeSet<String> = entries.iter().map(kind_of).collect();
    if kinds.len() == 1 {
        let kind = kinds.into_iter().next().unwrap_or_default();
        let mimes: std::collections::BTreeSet<Option<String>> =
            entries.iter().map(|entry| mime_of(entry, None)).collect();
        if mimes.len() == 1 && entries[0].kind == EntryKind::File {
            let mime = mimes.into_iter().next().flatten().unwrap_or_default();
            return crate::file_types::description(&mime);
        }
        kind
    } else {
        gettext("Several types")
    }
}

fn location_text(entries: &[Entry]) -> String {
    let parents: std::collections::BTreeSet<String> = entries
        .iter()
        .map(|entry| {
            lcmd_core::parent_location(&entry.location)
                .map_or_else(|| entry.location.to_string(), |parent| parent.to_string())
        })
        .collect();
    if parents.len() == 1 {
        let parent = parents.into_iter().next().unwrap_or_default();
        if entries.len() == 1 {
            entries[0].location.to_string()
        } else {
            parent
        }
    } else {
        gettext("Several folders")
    }
}

/// The size, counts and (for folders and selections) the calculation.
fn size_group(ctx: &Rc<Context>, entries: &[Entry]) -> adw::PreferencesGroup {
    let group = group(&pgettext("properties group", "Size"), None);
    let first = &entries[0];
    let needs_calculation = entries.len() > 1 || first.is_dir();
    let size = info_row(&pgettext("properties row", "Size"), "");
    size.set_widget_name("properties-size");
    group.add(&size);
    if !needs_calculation {
        let bytes = first.size.unwrap_or_default();
        size.set_subtitle(&exact_and_formatted(ctx, bytes));
        return group;
    }
    size.set_subtitle(&gettext("Calculating…"));
    let contents = info_row(&gettext("Contents"), "");
    contents.set_widget_name("properties-contents");
    contents.set_visible(false);
    group.add(&contents);

    let spinner = libadwaita::Spinner::new();
    spinner.set_size_request(16, 16);
    spinner.set_valign(gtk::Align::Center);
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    cancel.set_widget_name("properties-size-cancel");
    cancel.set_valign(gtk::Align::Center);
    cancel.set_tooltip_text(Some(&gettext("Cancel the size calculation")));
    size.add_suffix(&spinner);
    size.add_suffix(&cancel);
    let token = ctx.cancel.clone();
    {
        let token = token.clone();
        cancel.connect_clicked(move |_| token.cancel());
    }

    let selected_folders = entries.iter().filter(|entry| entry.is_dir()).count() as u64;
    let selected_files = entries.len() as u64 - selected_folders;
    let Some(window) = ctx.window.upgrade() else {
        return group;
    };
    let registry = window.registry();
    let locations = ctx.locations();
    let ctx = ctx.clone();
    spawn(
        move || total_size(&registry, &locations, &token),
        move |result| {
            spinner.set_visible(false);
            cancel.set_visible(false);
            match result {
                Ok(total) => {
                    size.set_subtitle(&exact_and_formatted(&ctx, total.bytes));
                    let files = total.files.saturating_sub(selected_files);
                    let folders = total.directories.saturating_sub(selected_folders);
                    let text = if selected_folders == 0 {
                        plural(total.files, "1 file", "{n} files")
                    } else {
                        let files = plural(files, "1 file", "{n} files");
                        let folders = plural(folders, "1 folder", "{n} folders");
                        // Translators: the contents of a folder; {files} and {folders}
                        // are counts such as "3 files" and "2 folders".
                        gettext("{files} and {folders} inside")
                            .fill(&[("files", &files), ("folders", &folders)])
                    };
                    contents.set_subtitle(&text);
                    contents.set_visible(true);
                }
                Err(VfsError::Cancelled) => size.set_subtitle(&gettext("Calculation cancelled")),
                Err(error) => {
                    // Translators: {error} is the reason the size could not be calculated.
                    size.set_subtitle(
                        &gettext("Size unavailable: {error}").fill(&[("error", &error)]),
                    );
                }
            }
        },
    );
    group
}

fn exact_and_formatted(ctx: &Context, bytes: u64) -> String {
    let exact = plural(bytes, "1 byte", "{n} bytes");
    let formatted = ctx.format_size(bytes);
    if formatted.ends_with(" B") {
        exact
    } else {
        format!("{formatted} ({exact})")
    }
}

fn total_size(
    registry: &lcmd_core::VfsRegistry,
    locations: &[lcmd_core::Location],
    cancel: &CancelToken,
) -> Result<DirectorySize, VfsError> {
    let mut total = DirectorySize::default();
    for location in locations {
        let vfs = registry.resolve(location);
        let size = calculate_directory_size(&*vfs, location, cancel)?;
        total.files += size.files;
        total.directories += size.directories;
        total.bytes += size.bytes;
    }
    Ok(total)
}

/// Whether the file `name` is run when opened, so no application opens it.
/// On Windows that is a program or batch file (GIO names the editor of a batch
/// file, or an application called `%1` for the command `"%1" %*`); elsewhere
/// only what is registered with that command.
fn opens_by_itself(
    name: &str,
    app_name: &str,
    executable: Option<&std::path::Path>,
    windows: bool,
) -> bool {
    use lcmd_core::launch::{ProgramKind, classify_windows};

    let program = windows
        && matches!(
            classify_windows(name),
            Some(ProgramKind::Program | ProgramKind::Batch)
        );
    program
        || app_name == "%1"
        || executable
            .and_then(std::path::Path::file_name)
            .is_some_and(|file| file == "%1")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::opens_by_itself;

    #[test]
    fn programs_and_batch_files_name_no_application() {
        let notepad = Some(Path::new("notepad.exe"));
        for name in ["a.exe", "A.COM", "run.bat", "run.cmd"] {
            assert!(opens_by_itself(name, "Notepad", notepad, true), "{name}");
            assert!(!opens_by_itself(name, "Notepad", notepad, false), "{name}");
        }
        assert!(!opens_by_itself("a.txt", "Notepad", notepad, true));
        // Another type whose command is the file itself.
        assert!(opens_by_itself("a.scr", "%1", Some(Path::new("%1")), true));
    }
}
