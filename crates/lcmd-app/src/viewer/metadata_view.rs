//! The metadata view: a scrollable column of groups describing one file or
//! folder. It is the "Metadata" mode of the F3 viewer and of the quick view,
//! and shares its group rendering with the Details page of the properties
//! editor.
//!
//! A file shows a "File" group (name, location, type, size, dates,
//! permissions) and the groups the core extracts from its content (for disc
//! and disk images: the image, its tracks or partitions and the first
//! entries of its root; the work stops when the view moves on). For
//! certificate and key files the extracted groups come first, the status
//! and common name of the first certificate at the top. A local
//! folder shows the "File" group, a "Contents" group with the recursive
//! counts and size, and the file system. A file or folder inside an archive,
//! a disk image or another VFS place shows what its entry reports (an
//! "Attributes" group: permissions, owner, packed size, method, …); a file's
//! content is read through the VFS within the extractor's limits, a folder's
//! contents are counted through the VFS that holds it. Everything that can block runs on a
//! worker thread; results that arrive after the view moved on are dropped.
//! Sizes use the configured size format at the time the view is built.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::SystemTime;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::property::keys;
use lcmd_core::{
    BasicPlatform, CancelToken, DirectorySize, DisplayContext, Entry, EntryKind, LocalVfs,
    Location, Metadata, MetadataError, MetadataKind, MetadataLimits, PlatformServices, ValueTone,
    VfsError, calculate_directory_size,
};
use libadwaita as adw;

use crate::i18n::{Fill, gettext, pgettext};
use crate::properties::{column, group, info_row, page, spawn};

/// Adds a group per metadata group, with one row per field. Row widget names
/// are `{prefix}-{key}`. Dates of certificates are shown in UTC in the
/// configured date format, and their status is taken now: coloured (style
/// classes `value-good`, `value-warning`, `value-error`) with an icon, the
/// text saying the same. Hexadecimal values (fingerprints) are monospace.
pub(crate) fn append_metadata(column: &gtk::Box, metadata: &Metadata, prefix: &str) {
    let now = lcmd_core::metadata::unix_seconds(SystemTime::now());
    let context = DisplayContext {
        format_size: &crate::appearance::size_format::format,
        format_utc: &crate::appearance::date_format::format_unix_utc,
        now,
    };
    for found in &metadata.groups {
        let description = found.description.map(gettext);
        let group = group(&gettext(&found.title), description.as_deref());
        for field in &found.fields {
            let text = field.value.display_with(&context);
            let row = info_row(&gettext(&field.label), &text);
            row.set_widget_name(&format!("{prefix}-{}", field.key));
            if field.value.is_monospace() {
                row.add_css_class("monospace-value");
            }
            let tone = match field.value.tone(now) {
                ValueTone::Normal => None,
                ValueTone::Good => Some(("value-good", "emblem-ok-symbolic")),
                ValueTone::Warning => Some(("value-warning", "dialog-warning-symbolic")),
                ValueTone::Error => Some(("value-error", "dialog-error-symbolic")),
            };
            if let Some((class, icon)) = tone {
                row.add_css_class(class);
                let image = gtk::Image::from_icon_name(icon);
                image.add_css_class("status-icon");
                // The subtitle says the same in words.
                image.set_accessible_role(gtk::AccessibleRole::Presentation);
                row.add_prefix(&image);
            }
            group.add(&row);
        }
        column.append(&group);
    }
}

/// Puts the file group and the extracted metadata on the page: certificate
/// details come first (their status and name matter most), everything else
/// after the file group.
fn append_file_and_metadata(
    column: &gtk::Box,
    file: impl FnOnce(&gtk::Box),
    metadata: Result<Option<Metadata>, MetadataError>,
) {
    let certificate = matches!(
        &metadata,
        Ok(Some(found)) if found.kind == MetadataKind::Certificate
    );
    let mut file = Some(file);
    if !certificate && let Some(file) = file.take() {
        file(column);
    }
    match metadata {
        Ok(Some(metadata)) => append_metadata(column, &metadata, "metadata-field"),
        Ok(None) => {}
        Err(error) => {
            append_error(column, &gettext("Details unavailable"), &error.to_string());
        }
    }
    if let Some(file) = file {
        file(column);
    }
}

/// A one-line message about what could not be read.
pub(crate) fn append_error(column: &gtk::Box, title: &str, message: &str) {
    let group = group("", None);
    let row = info_row(title, message);
    row.add_css_class("dim-label");
    group.add(&row);
    column.append(&group);
}

fn clear(column: &gtk::Box) {
    while let Some(child) = column.first_child() {
        column.remove(&child);
    }
}

/// Removes the old rows; the new ones are added right after, before the next
/// frame is drawn, and the page starts at the top.
fn begin_content(scroll: &gtk::ScrolledWindow, column: &gtk::Box) {
    clear(column);
    scroll.vadjustment().set_value(0.0);
}

fn notify_shown(shown: &ShownHandler) {
    let handler = shown.borrow().clone();
    if let Some(handler) = handler {
        handler();
    }
}

fn loading_group(text: &str) -> adw::PreferencesGroup {
    let group = group("", None);
    let row = info_row(text, "");
    row.set_subtitle("");
    let spinner = libadwaita::Spinner::new();
    spinner.set_size_request(16, 16);
    spinner.set_valign(gtk::Align::Center);
    row.add_suffix(&spinner);
    group.add(&row);
    group
}

/// What the "File" group shows.
struct Facts {
    name: String,
    location: String,
    mime: String,
    folder: bool,
    size: Option<u64>,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    accessed: Option<SystemTime>,
    permissions: Option<String>,
}

fn guess_mime(name: &str) -> String {
    gio::content_type_guess(Some(name), None).0.to_string()
}

impl Facts {
    /// Reads the file information of a local path (blocking).
    fn of_path(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        let name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let folder = meta.is_dir();
        Ok(Self {
            mime: if folder {
                "inode/directory".to_owned()
            } else {
                guess_mime(&name)
            },
            name,
            location: path.display().to_string(),
            folder,
            size: (!folder).then_some(meta.len()),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            accessed: meta.accessed().ok(),
            permissions: permissions_text(&meta),
        })
    }

    /// What a panel entry knows (no file system access).
    fn of_entry(entry: &Entry) -> Self {
        let name = entry.name.to_string_lossy().into_owned();
        let folder = entry.is_dir_like();
        Self {
            mime: entry.content_type.clone().unwrap_or_else(|| {
                if folder {
                    "inode/directory".to_owned()
                } else {
                    guess_mime(&name)
                }
            }),
            name,
            location: entry.location.to_string(),
            folder,
            size: if matches!(entry.kind, EntryKind::File) {
                entry.size
            } else {
                None
            },
            modified: entry.modified,
            created: entry.created,
            accessed: entry
                .property(keys::ACCESSED)
                .and_then(|value| value.as_time()),
            permissions: None,
        }
    }
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)] // The other platforms have no text.
fn permissions_text(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    let symbolic: String = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ]
    .iter()
    .map(|&(bit, letter)| if mode & bit != 0 { letter } else { '-' })
    .collect();
    Some(format!("{symbolic} ({:04o})", mode & 0o7777))
}

#[cfg(not(unix))]
fn permissions_text(_: &std::fs::Metadata) -> Option<String> {
    None
}

fn time_text(time: Option<SystemTime>) -> String {
    time.and_then(crate::appearance::date_format::format_system_time)
        .unwrap_or_else(|| gettext("Unknown"))
}

/// "1.5 MiB (1572864 bytes)", or just the bytes below a kilobyte.
pub(crate) fn exact_and_formatted(bytes: u64) -> String {
    let exact = lcmd_core::plural::plural(bytes, "1 byte", "{n} bytes");
    let formatted = crate::appearance::size_format::format(bytes);
    if formatted.ends_with(" B") {
        exact
    } else {
        format!("{formatted} ({exact})")
    }
}

fn file_group(facts: &Facts) -> adw::PreferencesGroup {
    let group = group(&gettext("File"), None);
    let add = |key: &str, title: &str, value: &str| {
        let row = info_row(title, value);
        row.set_widget_name(&format!("metadata-file-{key}"));
        group.add(&row);
    };
    add("name", &pgettext("properties row", "Name"), &facts.name);
    add("location", &gettext("Location"), &facts.location);
    let description = if facts.folder {
        gettext("Folder")
    } else {
        crate::file_types::description(&facts.mime)
    };
    add("type", &pgettext("properties row", "Type"), &description);
    if let Some(mime) = crate::file_types::mime_type(&facts.mime) {
        add("mime", &gettext("MIME type"), &mime);
    }
    if let Some(size) = facts.size {
        add(
            "size",
            &pgettext("properties row", "Size"),
            &exact_and_formatted(size),
        );
    }
    add("modified", &gettext("Modified"), &time_text(facts.modified));
    add("created", &gettext("Created"), &time_text(facts.created));
    add("accessed", &gettext("Accessed"), &time_text(facts.accessed));
    if let Some(permissions) = &facts.permissions {
        add("permissions", &gettext("Permissions"), permissions);
    }
    group
}

/// The "Attributes" group of an entry that is not on the local disk:
/// permissions, owner, link target and what its backend reports (packed
/// size, method, …). `None` when the entry has nothing of the kind.
fn attributes_group(entry: &Entry) -> Option<adw::PreferencesGroup> {
    let rows = lcmd_core::metadata::entry_rows(entry);
    if rows.is_empty() {
        return None;
    }
    let group = group(&gettext("Attributes"), None);
    for found in rows {
        let text = match &found.value {
            lcmd_core::PropertyValue::Size(bytes) => exact_and_formatted(*bytes),
            lcmd_core::PropertyValue::Time(time) => time_text(Some(*time)),
            other => other.display(),
        };
        let row = info_row(&gettext(&found.label), &text);
        row.set_widget_name(&format!("metadata-attr-{}", found.key));
        group.add(&row);
    }
    Some(group)
}

type ShownHandler = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// The scrollable metadata widget; see the module documentation.
pub(crate) struct MetadataView {
    scroll: gtk::ScrolledWindow,
    column: gtk::Box,
    generation: Rc<Cell<u64>>,
    cancel: RefCell<CancelToken>,
    /// Runs once the content of a file has replaced the previous one.
    shown: ShownHandler,
}

impl Drop for MetadataView {
    /// A view that goes away stops its reads.
    fn drop(&mut self) {
        self.cancel.borrow().cancel();
    }
}

impl MetadataView {
    pub fn new() -> Self {
        let column = column();
        column.set_widget_name("metadata-view-content");
        let scroll = page(&column);
        scroll.set_widget_name("metadata-view");
        scroll.set_focusable(true);
        scroll.set_hexpand(true);
        Self {
            scroll,
            column,
            generation: Rc::new(Cell::new(0)),
            cancel: RefCell::new(CancelToken::default()),
            shown: Rc::default(),
        }
    }

    /// `handler` runs each time the content of a file (or the message that
    /// replaces it) has been put on the page.
    pub fn set_shown_handler(&self, handler: impl Fn() + 'static) {
        self.shown.replace(Some(Rc::new(handler)));
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroll
    }

    /// Stops pending work; late results are dropped.
    pub fn cancel(&self) {
        self.cancel.borrow().cancel();
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    /// Starts a new content: drops the pending work of the old one. The old
    /// rows stay until the new ones can replace them in one step.
    fn reset(&self) -> (u64, CancelToken) {
        self.cancel();
        let token = CancelToken::default();
        self.cancel.replace(token.clone());
        (self.generation.get(), token)
    }

    /// Shows the file at `path`: its file information and extracted metadata.
    pub fn show_file(&self, path: &Path) {
        let (generation, token) = self.reset();
        if self.column.first_child().is_none() {
            self.column
                .append(&loading_group(&gettext("Reading metadata…")));
        }
        let path = path.to_owned();
        let column = self.column.clone();
        let scroll = self.scroll.clone();
        let shown = self.shown.clone();
        let current = self.generation.clone();
        spawn(
            move || {
                (
                    Facts::of_path(&path),
                    lcmd_core::metadata::extract_path_cancellable(
                        &path,
                        &MetadataLimits::default(),
                        &token,
                    ),
                )
            },
            move |(facts, metadata): (
                std::io::Result<Facts>,
                Result<Option<Metadata>, MetadataError>,
            )| {
                if current.get() != generation {
                    return;
                }
                begin_content(&scroll, &column);
                append_file_and_metadata(
                    &column,
                    |column| match facts {
                        Ok(facts) => column.append(&file_group(&facts)),
                        Err(error) => {
                            append_error(
                                column,
                                &gettext("File information unavailable"),
                                &error.to_string(),
                            );
                        }
                    },
                    metadata,
                );
                notify_shown(&shown);
            },
        );
    }

    /// Shows a file inside an archive, a disk image or another VFS place:
    /// what its entry says (`known`, else read through `vfs`) and the metadata
    /// of its content, read through `vfs` within the extractor's limits, on a
    /// worker thread that stops when the view moves on.
    pub fn show_member(
        &self,
        location: &Location,
        known: Option<Entry>,
        vfs: std::sync::Arc<dyn lcmd_core::Vfs>,
    ) {
        let (generation, token) = self.reset();
        if self.column.first_child().is_none() {
            self.column
                .append(&loading_group(&gettext("Reading metadata…")));
        }
        let location = location.clone();
        let column = self.column.clone();
        let scroll = self.scroll.clone();
        let shown = self.shown.clone();
        let current = self.generation.clone();
        spawn(
            move || {
                let entry = match known {
                    Some(entry) => Ok(entry),
                    None => vfs.stat_with_cancel(&location, &token),
                };
                let metadata = match &entry {
                    Ok(entry) if entry.is_dir_like() => Ok(None),
                    Ok(entry) => vfs
                        .open_read_with_cancel(&location, &token)
                        .map_err(|error| MetadataError::Io(std::io::Error::other(error)))
                        .and_then(|reader| {
                            lcmd_core::metadata::extract_cancellable(
                                reader,
                                &entry.name.to_string_lossy(),
                                &MetadataLimits::default(),
                                &token,
                            )
                        }),
                    Err(_) => Ok(None),
                };
                (entry, metadata)
            },
            move |(entry, metadata): (
                Result<Entry, VfsError>,
                Result<Option<Metadata>, MetadataError>,
            )| {
                if current.get() != generation {
                    return;
                }
                begin_content(&scroll, &column);
                append_file_and_metadata(
                    &column,
                    |column| match entry {
                        Ok(entry) => {
                            column.append(&file_group(&Facts::of_entry(&entry)));
                            if let Some(attributes) = attributes_group(&entry) {
                                column.append(&attributes);
                            }
                        }
                        Err(error) => {
                            append_error(
                                column,
                                &gettext("File information unavailable"),
                                &error.to_string(),
                            );
                        }
                    },
                    metadata,
                );
                notify_shown(&shown);
            },
        );
    }

    /// Shows a folder: its file information and, for a local folder or one in
    /// an archive or disk image, the recursive contents (and for a local one
    /// the file system), computed on a worker thread.
    ///
    /// `vfs` reads the folder: the backend the registry resolves for its
    /// location (an archive or disk image backend, or the local one, which is
    /// the elevation helper while the window works with administrator rights).
    #[allow(clippy::too_many_lines)] // The rows, two workers and their results belong together.
    pub fn show_folder(&self, entry: &Entry, vfs: std::sync::Arc<dyn lcmd_core::Vfs>) {
        let (generation, token) = self.reset();
        begin_content(&self.scroll, &self.column);
        self.column.append(&file_group(&Facts::of_entry(entry)));
        let local_path = match &entry.location {
            Location::Local(path) => Some(path.clone()),
            Location::Archive { .. } => {
                if let Some(attributes) = attributes_group(entry) {
                    self.column.append(&attributes);
                }
                None
            }
            _ => {
                append_error(
                    &self.column,
                    &gettext("Contents"),
                    &gettext("The contents are calculated for local folders and archives only"),
                );
                return;
            }
        };

        let contents = group(&gettext("Contents"), None);
        let rows = ["items", "files", "folders", "size"].map(|key| {
            let title = match key {
                "items" => gettext("Items"),
                "files" => gettext("Files"),
                "folders" => gettext("Folders"),
                _ => gettext("Total size"),
            };
            let row = info_row(&title, &gettext("Calculating…"));
            row.set_widget_name(&format!("metadata-contents-{key}"));
            contents.add(&row);
            row
        });
        let spinner = libadwaita::Spinner::new();
        spinner.set_size_request(16, 16);
        spinner.set_valign(gtk::Align::Center);
        rows[0].add_suffix(&spinner);
        self.column.append(&contents);

        let location = entry.location.clone();
        let current = self.generation.clone();
        let work_token = token.clone();
        spawn(
            move || calculate_directory_size(vfs.as_ref(), &location, &work_token),
            {
                let current = current.clone();
                move |result: Result<DirectorySize, VfsError>| {
                    if current.get() != generation || token.is_cancelled() {
                        return;
                    }
                    spinner.set_visible(false);
                    let [items, files, folders, size] = &rows;
                    match result {
                        Ok(total) => {
                            let inside = total.directories.saturating_sub(1);
                            items.set_subtitle(&(total.files + inside).to_string());
                            files.set_subtitle(&total.files.to_string());
                            folders.set_subtitle(&inside.to_string());
                            size.set_subtitle(&exact_and_formatted(total.bytes));
                        }
                        Err(error) => {
                            for row in &rows {
                                row.set_subtitle(&gettext("Unavailable"));
                            }
                            // Translators: {error} is the reason the size could not be calculated.
                            size.set_subtitle(
                                &gettext("Unavailable: {error}").fill(&[("error", &error)]),
                            );
                        }
                    }
                }
            },
        );

        let Some(path) = local_path else { return };
        let location = entry.location.clone();
        let column = self.column.clone();
        spawn(
            move || {
                (
                    LocalVfs::mount_of(&path).map(|mount| mount.fs_type),
                    BasicPlatform.free_space(&location).ok(),
                )
            },
            move |(fs_type, space): (Option<String>, Option<lcmd_core::FreeSpace>)| {
                if current.get() != generation || (fs_type.is_none() && space.is_none()) {
                    return;
                }
                let group = group(&gettext("File system"), None);
                if let Some(fs_type) = fs_type {
                    let row = info_row(&pgettext("properties row", "Type"), &fs_type);
                    row.set_widget_name("metadata-fs-type");
                    group.add(&row);
                }
                if let Some(space) = space.filter(|space| space.total > 0) {
                    let row = info_row(
                        &gettext("Free space"),
                        // Translators: {free} and {total} are sizes such as "1.5 GiB".
                        &gettext("{free} free of {total}").fill(&[
                            (
                                "free",
                                &crate::appearance::size_format::format(space.available),
                            ),
                            (
                                "total",
                                &crate::appearance::size_format::format(space.total),
                            ),
                        ]),
                    );
                    row.set_widget_name("metadata-fs-space");
                    group.add(&row);
                }
                column.append(&group);
            },
        );
    }
}
