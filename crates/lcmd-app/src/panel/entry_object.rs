use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use glib::prelude::*;
use glib::subclass::prelude::*;
use lcmd_core::{CancelToken, Entry, EntryKind};

use crate::i18n::ngettext;

/// Icons already built: one per folder, program and (lowercase) extension.
#[derive(Default)]
struct IconCache {
    directory: Option<gio::Icon>,
    executable: Option<gio::Icon>,
    special: Option<gio::Icon>,
    files: HashMap<String, gio::Icon>,
}

thread_local! {
    static ICONS: RefCell<IconCache> = RefCell::new(IconCache::default());
}

pub(super) fn icon_for(name: &str, directory: bool) -> gio::Icon {
    icon_for_kind(name, directory, false)
}

/// The icon of a program without a more specific one.
pub(crate) const EXECUTABLE_ICON: &str = "application-x-executable";

/// The icon of a device, FIFO, socket or archive hard link: not a file with
/// content, so not the file icon. Adwaita has it; other themes fall back to the
/// generic file icons ([`GENERIC_FILE_ICONS`]).
pub(crate) const SPECIAL_ICON: &str = "application-x-addon";

/// Generic icon names tried after the ones of a content type. Themes name the
/// "any file" icon differently (Adwaita `application-x-generic`, Breeze and
/// Papirus `application-octet-stream`, `unknown`); without a fallback a type
/// the theme does not know shows GTK's red missing-image icon.
const GENERIC_FILE_ICONS: [&str; 4] = [
    "application-x-generic",
    "application-octet-stream",
    "text-x-generic",
    "unknown",
];

/// Extra icon names for disk images, tried before the generic ones.
fn disk_image_icons(name: &str) -> &'static [&'static str] {
    let extension = std::path::Path::new(name)
        .extension()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "iso" | "udf" | "nrg" | "cue" | "mds" => &["application-x-cd-image", "media-optical"],
        "img" | "raw" | "qcow" | "qcow2" | "vhd" | "vhdx" | "vmdk" | "vdi" | "luks" | "dmg" => {
            &["application-x-raw-disk-image", "drive-harddisk"]
        }
        "squashfs" | "sqfs" => &["package-x-generic"],
        _ => &[],
    }
}

/// The icon names for a file: the content type's own, then `extra`, then the
/// generic ones, without duplicates.
fn names_with_fallbacks(own: &[String], extra: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in own
        .iter()
        .map(String::as_str)
        .chain(extra.iter().copied())
        .chain(GENERIC_FILE_ICONS)
    {
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

/// The icon of a file of `content_type` named `name`, with generic fallbacks.
pub(crate) fn file_icon_with_fallbacks(content_type: &str, name: &str) -> gio::Icon {
    let own: Vec<String> = gio::content_type_get_icon(content_type)
        .downcast_ref::<gio::ThemedIcon>()
        .map(|icon| icon.names().iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    let names = names_with_fallbacks(&own, disk_image_icons(name));
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    gio::ThemedIcon::from_names(&refs).upcast()
}

/// A local file with the execute bit whose name says nothing about its type
/// (no or an unknown extension): a program. Looks at the listing's metadata
/// only (no file is opened), so a script and a binary look alike.
fn is_unknown_executable(entry: &Entry, name: &str) -> bool {
    cfg!(unix)
        && matches!(entry.location, lcmd_core::Location::Local(_))
        && matches!(entry.kind, EntryKind::File)
        && entry.attrs.unix_mode.is_some_and(|mode| mode & 0o111 != 0)
        && gio::content_type_is_unknown(&gio::content_type_guess(Some(name), None).0)
}

pub(crate) fn icon_for_kind(name: &str, directory: bool, executable: bool) -> gio::Icon {
    ICONS.with(|icons| {
        let mut icons = icons.borrow_mut();
        if directory {
            return icons
                .directory
                .get_or_insert_with(|| gio::ThemedIcon::new("folder").upcast())
                .clone();
        }
        if executable {
            return icons
                .executable
                .get_or_insert_with(|| {
                    gio::ThemedIcon::from_names(&[EXECUTABLE_ICON, "application-x-generic"])
                        .upcast()
                })
                .clone();
        }
        // Looked up by the borrowed extension; only a name with capitals is
        // lowercased into a new string.
        let extension = std::path::Path::new(name)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or_default();
        let key = if extension.chars().any(char::is_uppercase) {
            Cow::Owned(extension.to_lowercase())
        } else {
            Cow::Borrowed(extension)
        };
        if let Some(icon) = icons.files.get(key.as_ref()) {
            return icon.clone();
        }
        let (content_type, _) = gio::content_type_guess(Some(name), None);
        let icon = file_icon_with_fallbacks(&content_type, name);
        icons.files.insert(key.into_owned(), icon.clone());
        icon
    })
}

/// The text of the Ext column: the part after the last dot of a file name
/// (`gz` for `report.tar.gz`); empty for directories, dotfiles and names
/// without an extension. The Name column always shows the whole `name`.
pub(crate) fn extension_of(name: &str, dir_like: bool) -> String {
    lcmd_core::entry::extension(name, dir_like).map_or_else(String::new, str::to_owned)
}

/// Text of the Name column. `split` (the Ext column is shown) removes the
/// extension that column shows, from the name or the branch-relative path.
/// Directories, dotfiles and names without an extension keep their whole name.
pub(crate) fn name_column_text(name: &str, path: &str, dir_like: bool, split: bool) -> String {
    let full = if path.is_empty() { name } else { path };
    let ext = extension_of(name, dir_like);
    if !split || ext.is_empty() {
        return full.to_owned();
    }
    full.strip_suffix(&format!(".{ext}"))
        .unwrap_or(full)
        .to_owned()
}

/// The Deleted column text of a trash item: its deletion time in the active date
/// format; empty for anything else.
fn deleted_text(entry: &Entry) -> String {
    match entry.extra.get(lcmd_core::trash::APP_TRASH_DELETED) {
        Some(lcmd_core::PropertyValue::Time(time)) => {
            crate::appearance::date_format::format_system_time(*time).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// The Modified column text: the modification time in the active date format.
fn modified_text(entry: &Entry) -> String {
    entry
        .modified
        .and_then(crate::appearance::date_format::format_system_time)
        .unwrap_or_default()
}

/// The Attrs column text: octal permissions, `R` for a read-only file without
/// them; nothing for the "Others" row of a disk usage listing.
fn attrs_text(entry: &Entry) -> String {
    if is_others(entry) {
        return String::new();
    }
    entry.attrs.unix_mode.map_or_else(
        || windows_attrs_text(entry),
        |mode| format!("{:04o}", mode & 0o7777),
    )
}

/// The letters of an entry without a Unix mode: read-only, hidden and system
/// (the last two only where Windows attributes are known).
fn windows_attrs_text(entry: &Entry) -> String {
    let flags = entry.attrs.windows_flags;
    [
        (
            entry.attrs.readonly || flags & lcmd_core::property::win_attr::READONLY != 0,
            'R',
        ),
        (flags & lcmd_core::property::win_attr::HIDDEN != 0, 'H'),
        (flags & lcmd_core::property::win_attr::SYSTEM != 0, 'S'),
    ]
    .into_iter()
    .filter_map(|(set, letter)| set.then_some(letter))
    .collect()
}

/// The Origin column text of a trash item: the folder it was deleted from.
fn origin_text(entry: &Entry) -> String {
    match entry.extra.get(lcmd_core::trash::APP_TRASH_ORIGIN) {
        Some(lcmd_core::PropertyValue::Text(text)) => text.to_string(),
        _ => String::new(),
    }
}

/// The icon of a row of `entry` named `name`.
fn icon_of(entry: &Entry, name: &str) -> gio::Icon {
    if is_others(entry) {
        gio::ThemedIcon::new("view-more-symbolic").upcast()
    } else if matches!(entry.kind, EntryKind::Special) {
        special_icon()
    } else {
        icon_for_kind(
            name,
            entry.is_dir_like(),
            is_unknown_executable(entry, name),
        )
    }
}

/// The icon of [`EntryKind::Special`] entries.
pub(crate) fn special_icon() -> gio::Icon {
    ICONS.with(|icons| {
        icons
            .borrow_mut()
            .special
            .get_or_insert_with(|| {
                let names = names_with_fallbacks(&[SPECIAL_ICON.to_owned()], &[]);
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                gio::ThemedIcon::from_names(&names).upcast()
            })
            .clone()
    })
}

pub(super) fn is_others(entry: &Entry) -> bool {
    matches!(
        entry.extra.get(lcmd_core::disk_usage::APP_USAGE_OTHERS),
        Some(lcmd_core::PropertyValue::Bool(true))
    )
}

/// The label of the "Others" row of a disk usage listing: "Others (3 items)".
fn others_label(entry: &Entry) -> Option<String> {
    if !is_others(entry) {
        return None;
    }
    let count = match entry.extra.get(lcmd_core::disk_usage::APP_USAGE_COUNT) {
        Some(lcmd_core::PropertyValue::UInt(count)) => *count,
        _ => 0,
    };
    // Translators: the row that sums up all smaller items of a disk usage listing; {n} is how many items it stands for.
    Some(ngettext("Others (1 item)", "Others ({n} items)", count))
}

/// The total size and the share bar (whole percent) of a disk usage row.
fn usage_columns(entry: &Entry) -> Option<(u64, u8)> {
    use lcmd_core::PropertyValue;
    use lcmd_core::disk_usage::{APP_USAGE_SHARE, APP_USAGE_SIZE};
    let PropertyValue::Size(size) = entry.extra.get(APP_USAGE_SIZE)? else {
        return None;
    };
    let permille = match entry.extra.get(APP_USAGE_SHARE) {
        Some(PropertyValue::UInt(permille)) => *permille,
        _ => 0,
    };
    Some((*size, percent_of(permille)))
}

/// The Size column text of a row before folder sizes: the total of a disk usage
/// row, nothing for a folder, the byte size of a file, in the active size format.
fn size_text(entry: &Entry, usage: Option<(u64, u8)>, dir_like: bool) -> String {
    if let Some((size, _)) = usage {
        crate::appearance::size_format::format(size)
    } else if dir_like {
        String::new()
    } else {
        entry
            .size
            .map_or_else(String::new, crate::appearance::size_format::format)
    }
}

/// Per-mille to whole percent, rounded to nearest; a non-zero share never shows as 0.
pub(crate) fn percent_of(permille: u64) -> u8 {
    if permille == 0 {
        return 0;
    }
    u8::try_from(((permille + 5) / 10).clamp(1, 100)).unwrap_or(100)
}

mod imp {
    #[allow(clippy::wildcard_imports)]
    use super::*;

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::EntryObject)]
    pub struct EntryObject {
        #[property(get, set)]
        pub(super) name: RefCell<String>,
        /// Where the entry is, in a view that names rows so; empty elsewhere.
        #[property(get, set)]
        pub(super) path: RefCell<String>,
        /// The texts below are formatted on first use (rows off screen never
        /// are) and cached; see [`EntryObject::refresh_date`] for the refresh.
        #[property(get = Self::ext_text, set = Self::set_ext_text, type = String)]
        pub(super) ext: RefCell<Option<String>>,
        /// What the Name column shows: the full name or path, or without the
        /// extension while the Ext column is shown.
        #[property(get, set)]
        pub(super) column_name: RefCell<String>,
        #[property(get = Self::size_text, set = Self::set_size_text, type = String)]
        pub(super) size: RefCell<Option<String>>,
        #[property(get = Self::modified_text, set = Self::set_modified_text, type = String)]
        pub(super) modified: RefCell<Option<String>>,
        /// The folder a trash item was deleted from; empty outside the trash.
        #[property(get = Self::origin_text, set = Self::set_origin_text, type = String)]
        pub(super) origin: RefCell<Option<String>>,
        /// When a trash item was deleted; empty outside the trash.
        #[property(get = Self::deleted_text, set = Self::set_deleted_text, type = String)]
        pub(super) deleted: RefCell<Option<String>>,
        #[property(get, set)]
        pub(super) kind: RefCell<String>,
        #[property(get, set)]
        pub(super) marked: Cell<bool>,
        #[property(get, set)]
        pub(super) color_class: RefCell<String>,
        #[property(get = Self::icon_value, set = Self::set_icon_value, type = Option<gio::Icon>)]
        pub(super) icon: RefCell<Option<gio::Icon>>,
        /// Git status symbol of the Git column (empty: clean or no repository),
        /// its tooltip and its CSS class (`git-warning`, …); see `crate::tools::git_view`.
        #[property(get, set)]
        pub(super) git: RefCell<String>,
        #[property(get, set)]
        pub(super) git_tip: RefCell<String>,
        #[property(get, set)]
        pub(super) git_class: RefCell<String>,
        /// The comment of the entry on one line (the Comment column) and in
        /// full (its tooltip); empty without a comment.
        #[property(get, set)]
        pub(super) comment: RefCell<String>,
        #[property(get, set)]
        pub(super) comment_tip: RefCell<String>,
        /// The Owner column text; see [`EntryObject::refresh_owner`].
        #[property(get = Self::owner_text, set = Self::set_owner_text, type = String)]
        pub(super) owner: RefCell<Option<String>>,
        pub entry: RefCell<Option<Arc<Entry>>>,
        /// Share of the listed total in whole percent (disk usage rows only).
        pub usage_percent: Cell<Option<u8>>,
        pub attrs: RefCell<Option<String>>,
        pub thumbnail_cancel: RefCell<Option<CancelToken>>,
        pub thumbnail_request_id: Cell<u64>,
    }

    /// Generates the cached text accessors: the getter formats on first use
    /// from the entry (`$compute`), the setter stores a text as is.
    macro_rules! lazy_texts {
        ($($field:ident, $with:ident, $get:ident, $set:ident, $compute:expr;)*) => {
            impl EntryObject {
                $(
                    pub(super) fn $with<R>(&self, f: impl FnOnce(&str) -> R) -> R {
                        self.with_cached(&self.$field, $compute, f)
                    }

                    fn $get(&self) -> String {
                        self.$with(str::to_owned)
                    }

                    fn $set(&self, text: String) {
                        *self.$field.borrow_mut() = Some(text);
                    }
                )*
            }
        };
    }

    lazy_texts! {
        ext, ext_with, ext_text, set_ext_text, |this, entry| lcmd_core::shown_name(&extension_of(&this.name.borrow(), entry.is_dir_like())).into_owned();
        size, size_with, size_text, set_size_text, |_, entry| size_text(entry, usage_columns(entry), entry.is_dir_like());
        modified, modified_with, modified_text, set_modified_text, |_, entry| modified_text(entry);
        origin, origin_with, origin_text, set_origin_text, |_, entry| origin_text(entry);
        deleted, deleted_with, deleted_text, set_deleted_text, |_, entry| deleted_text(entry);
        owner, owner_with, owner_text, set_owner_text, |_, entry| crate::tools::owner_names::text(entry);
    }

    impl EntryObject {
        /// Runs `f` on the text cached in `cell`, formatting it from the entry
        /// first if nothing was read or set yet (empty without an entry).
        pub(super) fn with_cached<R>(
            &self,
            cell: &RefCell<Option<String>>,
            compute: impl FnOnce(&Self, &Entry) -> String,
            f: impl FnOnce(&str) -> R,
        ) -> R {
            if cell.borrow().is_none() {
                let text = self
                    .entry
                    .borrow()
                    .as_deref()
                    .map(|entry| compute(self, entry))
                    .unwrap_or_default();
                *cell.borrow_mut() = Some(text);
            }
            f(cell.borrow().as_deref().unwrap_or_default())
        }

        pub(super) fn attrs_with<R>(&self, f: impl FnOnce(&str) -> R) -> R {
            self.with_cached(&self.attrs, |_, entry| attrs_text(entry), f)
        }

        fn icon_value(&self) -> Option<gio::Icon> {
            if self.icon.borrow().is_none() {
                let icon = self
                    .entry
                    .borrow()
                    .as_deref()
                    .map(|entry| icon_of(entry, &self.name.borrow()));
                *self.icon.borrow_mut() = icon;
            }
            self.icon.borrow().clone()
        }

        fn set_icon_value(&self, icon: Option<gio::Icon>) {
            *self.icon.borrow_mut() = icon;
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EntryObject {
        const NAME: &'static str = "LcmdEntryObject";
        type Type = super::EntryObject;
    }

    #[glib::derived_properties]
    impl ObjectImpl for EntryObject {}
}

glib::wrapper! {
    pub struct EntryObject(ObjectSubclass<imp::EntryObject>);
}

impl EntryObject {
    pub fn parent() -> Self {
        glib::Object::builder()
            .property("name", "..")
            .property("column-name", "..")
            .property("kind", "directory")
            .property("icon", gio::ThemedIcon::new("go-up-symbolic"))
            .build()
    }

    /// `paths` is set for rows of a view that names them by where they are.
    pub fn new(
        entry: Arc<Entry>,
        marked: bool,
        color_class: String,
        paths: Option<&super::RowPaths>,
    ) -> Self {
        let path = paths.map_or_else(String::new, |paths| paths.of(&entry));
        let others = others_label(&entry);
        let path = if others.is_some() && !path.is_empty() {
            others.clone().unwrap_or_default()
        } else {
            path
        };
        // The rows of a duplicate search show where each file is, not its bare name.
        let path = lcmd_core::duplicates::path_of(&entry).unwrap_or(path);
        let name = others.unwrap_or_else(|| entry.name.to_string_lossy().into_owned());
        let path_or_name = if path.is_empty() {
            name.clone()
        } else {
            path.clone()
        };
        let kind = match entry.kind {
            EntryKind::Dir => "directory",
            EntryKind::File => "file",
            EntryKind::Symlink { .. } => "symlink",
            EntryKind::Special => "special",
        };
        // The fields are filled in directly: setting twelve properties through
        // the GObject machinery made creating the objects of a big listing take
        // about as long as reading it. Nothing listens to a new object. The
        // texts and the icon stay empty until a row first shows them.
        let object: Self = glib::Object::new();
        let imp = object.imp();
        *imp.name.borrow_mut() = name;
        *imp.path.borrow_mut() = path;
        *imp.column_name.borrow_mut() = match lcmd_core::shown_name(&path_or_name) {
            std::borrow::Cow::Borrowed(_) => path_or_name,
            std::borrow::Cow::Owned(marked) => marked,
        };
        kind.clone_into(&mut imp.kind.borrow_mut());
        imp.marked.set(marked);
        *imp.color_class.borrow_mut() = color_class;
        imp.usage_percent
            .set(usage_columns(&entry).map(|(_, percent)| percent));
        *imp.entry.borrow_mut() = Some(entry);
        object
    }

    /// Whether the row is marked, read without the property machinery (the
    /// render loop asks for every row).
    pub(super) fn is_marked(&self) -> bool {
        self.imp().marked.get()
    }

    /// Runs `f` on the text a column shows for this row, read from the object
    /// itself: binding a row used to fetch it through the `GObject` property
    /// machinery, which copies the text twice per cell.
    pub(super) fn with_text<R>(&self, property: &str, f: impl FnOnce(&str) -> R) -> R {
        let imp = self.imp();
        match property {
            "attrs" => imp.attrs_with(f),
            "ext" => imp.ext_with(f),
            "size" => imp.size_with(f),
            "modified" => imp.modified_with(f),
            "origin" => imp.origin_with(f),
            "deleted" => imp.deleted_with(f),
            "git" => f(&imp.git.borrow()),
            "comment" => f(&imp.comment.borrow()),
            "owner" => imp.owner_with(f),
            _ => f(&self.property::<String>(property)),
        }
    }

    /// The icon of the row.
    pub(super) fn imp_icon(&self) -> Option<gio::Icon> {
        self.icon()
    }

    /// Whether the row belongs to a group of duplicates.
    pub(super) fn has_group(&self) -> bool {
        self.imp()
            .entry
            .borrow()
            .as_deref()
            .is_some_and(|source| lcmd_core::duplicates::group_of(source).is_some())
    }

    /// Runs `f` on the colour class of the row (empty: none).
    pub(super) fn with_color_class<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        f(&self.imp().color_class.borrow())
    }

    /// Whether the row shows a path (branch, search and duplicate views)
    /// rather than the bare name.
    pub(super) fn has_path(&self) -> bool {
        !self.imp().path.borrow().is_empty()
    }

    /// Shows the Git status `cell` in the Git column (nothing for `None`); bound
    /// cells follow, so no re-listing is needed.
    pub fn apply_git(&self, cell: Option<&lcmd_core::git::GitCell>) {
        if cell.is_none() {
            let imp = self.imp();
            if imp.git.borrow().is_empty()
                && imp.git_tip.borrow().is_empty()
                && imp.git_class.borrow().is_empty()
            {
                return;
            }
        }
        let (symbol, tip, class) = cell.map_or_else(Default::default, |cell| {
            let text = crate::tools::git_view::cell_text(cell);
            (text.symbol, text.tooltip, text.class.to_owned())
        });
        if self.git() != symbol {
            self.set_git(symbol);
        }
        if self.git_tip() != tip {
            self.set_git_tip(tip);
        }
        if self.git_class() != class {
            self.set_git_class(class);
        }
    }

    /// Shows the file comment `text` in the Comment column (nothing for
    /// `None`); bound cells follow, so no re-listing is needed.
    pub fn apply_comment(&self, text: Option<&str>) {
        let (line, full) = text.map_or_else(Default::default, |text| {
            (lcmd_core::comments::one_line(text), text.to_owned())
        });
        if self.comment() != line {
            self.set_comment(line);
        }
        if self.comment_tip() != full {
            self.set_comment_tip(full);
        }
    }

    /// Re-render the Date text with the active `general.date_format`; bound
    /// labels follow the property, so no re-listing is needed.
    pub fn refresh_date(&self) {
        // Texts nobody read yet are formatted with the new format on first use.
        let Some(entry) = self.entry() else {
            return;
        };
        if self.imp().modified.borrow().is_some() {
            let text = modified_text(&entry);
            if self.modified() != text {
                self.set_modified(text);
            }
        }
        if self.imp().deleted.borrow().is_some() {
            let deleted = deleted_text(&entry);
            if self.deleted() != deleted {
                self.set_deleted(deleted);
            }
        }
    }

    /// Re-render the Owner text once more account names are known; bound
    /// labels follow the property.
    pub fn refresh_owner(&self) {
        // A text nobody read yet is formatted on first use.
        if self.imp().owner.borrow().is_none() {
            return;
        }
        let Some(entry) = self.entry() else {
            return;
        };
        let text = crate::tools::owner_names::text(&entry);
        if self.owner() != text {
            self.set_owner(text);
        }
    }

    /// Re-render the Size text after `general.size_units` changed. A folder's
    /// computed size is shown again by [`PanelView::apply_folder_size`].
    pub fn refresh_size(&self) {
        let Some(entry) = self.entry() else {
            return;
        };
        if self.imp().size.borrow().is_none() {
            return;
        }
        let usage = usage_columns(&entry);
        let text = size_text(&entry, usage, entry.is_dir_like());
        if self.size() != text {
            self.set_size(text);
        }
    }

    /// Re-render the Name column text for `split` (see [`name_column_text`]);
    /// bound labels follow the property, so no re-listing is needed.
    pub fn apply_name_split(&self, split: bool) {
        let imp = self.imp();
        let dir_like = imp
            .entry
            .borrow()
            .as_deref()
            .is_some_and(lcmd_core::Entry::is_dir_like);
        let text = name_column_text(&imp.name.borrow(), &imp.path.borrow(), dir_like, split);
        let text = lcmd_core::shown_name(&text).into_owned();
        if *imp.column_name.borrow() != text {
            self.set_column_name(text);
        }
    }

    /// The full text of a row as shown: the branch-relative path, else the file
    /// name, with control characters marked.
    pub fn display_name(&self) -> String {
        let path = self.path();
        let full = if path.is_empty() { self.name() } else { path };
        match lcmd_core::shown_name(&full) {
            std::borrow::Cow::Borrowed(_) => full,
            std::borrow::Cow::Owned(marked) => marked,
        }
    }

    /// The share bar of a disk usage row: whole percent of the listed total, at least 1
    /// for a non-empty share.
    pub fn usage_percent(&self) -> Option<u8> {
        self.imp().usage_percent.get()
    }

    pub fn entry(&self) -> Option<Arc<Entry>> {
        self.imp().entry.borrow().clone()
    }

    pub fn attrs(&self) -> String {
        self.imp().attrs_with(str::to_owned)
    }

    pub fn begin_thumbnail(&self, cancel: CancelToken) -> u64 {
        if let Some(previous) = self.imp().thumbnail_cancel.borrow_mut().take() {
            previous.cancel();
        }
        let request_id = self.imp().thumbnail_request_id.get().wrapping_add(1);
        self.imp().thumbnail_request_id.set(request_id);
        *self.imp().thumbnail_cancel.borrow_mut() = Some(cancel);
        request_id
    }

    pub fn thumbnail_request_id(&self) -> u64 {
        self.imp().thumbnail_request_id.get()
    }

    pub fn cancel_thumbnail(&self) {
        if let Some(cancel) = self.imp().thumbnail_cancel.borrow_mut().take() {
            cancel.cancel();
        }
        self.imp()
            .thumbnail_request_id
            .set(self.imp().thumbnail_request_id.get().wrapping_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GENERIC_FILE_ICONS, SPECIAL_ICON, attrs_text, disk_image_icons, extension_of,
        name_column_text, names_with_fallbacks, special_icon,
    };

    #[test]
    fn the_icon_of_special_files_falls_back_to_every_generic_file_icon() {
        // Breeze has neither `application-x-addon` nor `application-x-generic`:
        // a socket showed GTK's missing-image icon.
        use gtk::prelude::*;
        let icon = special_icon()
            .downcast::<gio::ThemedIcon>()
            .expect("a themed icon");
        let names = icon.names();
        assert_eq!(names[0], SPECIAL_ICON);
        for generic in GENERIC_FILE_ICONS {
            assert!(names.iter().any(|name| name == generic), "{generic}");
        }
    }

    #[test]
    fn every_file_icon_ends_in_the_generic_fallbacks() {
        // A content type the icon theme does not know (Breeze has no icon for
        // `application/vnd.efi.img`, the type of `*.img`) must still resolve.
        let own = vec!["application-vnd.efi.img".to_owned()];
        for name in [
            "luks.img", "a.iso", "a.qcow2", "a.vhd", "a.vhdx", "a.vmdk", "a.vdi", "a.zip", "a.7z",
            "a.gpg", "plain",
        ] {
            let names = names_with_fallbacks(&own, disk_image_icons(name));
            assert_eq!(names[0], "application-vnd.efi.img");
            for generic in GENERIC_FILE_ICONS {
                assert!(names.iter().any(|n| n == generic), "{name}: {generic}");
            }
            let mut unique = names.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), names.len(), "{name}: duplicates");
        }
        assert!(disk_image_icons("x.vmdk").contains(&"drive-harddisk"));
        assert!(disk_image_icons("x.iso").contains(&"media-optical"));
        assert_eq!(disk_image_icons("x.txt"), [] as [&str; 0]);
    }

    #[test]
    fn name_column_text_drops_only_the_extension_shown_in_ext() {
        assert_eq!(
            name_column_text("report.tar.gz", "", false, true),
            "report.tar"
        );
        assert_eq!(
            name_column_text("report.tar.gz", "", false, false),
            "report.tar.gz"
        );
        assert_eq!(name_column_text(".bashrc", "", false, true), ".bashrc");
        assert_eq!(name_column_text("Makefile", "", false, true), "Makefile");
        assert_eq!(name_column_text("dir.d", "", true, true), "dir.d");
        assert_eq!(name_column_text("trailing.", "", false, true), "trailing.");
        assert_eq!(
            name_column_text("report.tar.gz", "src/report.tar.gz", false, true),
            "src/report.tar"
        );
        assert_eq!(
            name_column_text("report.tar.gz", "src/report.tar.gz", false, false),
            "src/report.tar.gz"
        );
        assert_eq!(name_column_text("d.x", "src/d.x", true, true), "src/d.x");
    }

    #[test]
    fn parent_row_has_its_name_text_from_construction() {
        let parent = super::EntryObject::parent();
        assert_eq!(parent.column_name(), "..");
        assert_eq!(parent.display_name(), "..");
    }

    #[test]
    fn ext_column_splits_at_the_last_dot_and_name_keeps_everything() {
        assert_eq!(extension_of("report.tar.gz", false), "gz");
        assert_eq!(extension_of("notes.txt", false), "txt");
        assert_eq!(extension_of("Makefile", false), "");
        assert_eq!(extension_of(".bashrc", false), "");
        assert_eq!(extension_of("trailing.", false), "");
        assert_eq!(extension_of("dir.d", true), "");
    }

    #[test]
    fn the_attr_column_shows_the_letters_where_there_is_no_unix_mode() {
        use lcmd_core::property::win_attr;
        let mut entry = lcmd_core::Entry {
            name: "a".into(),
            location: lcmd_core::Location::local("/a"),
            kind: lcmd_core::EntryKind::File,
            size: None,
            modified: None,
            created: None,
            attrs: lcmd_core::Attrs::default(),
            content_type: None,
            extra: lcmd_core::Properties::default(),
        };
        assert_eq!(attrs_text(&entry), "");
        entry.attrs.windows_flags = win_attr::HIDDEN | win_attr::SYSTEM | win_attr::READONLY;
        assert_eq!(attrs_text(&entry), "RHS");
        entry.attrs.windows_flags = win_attr::HIDDEN;
        assert_eq!(attrs_text(&entry), "H");
        entry.attrs.unix_mode = Some(0o100_644);
        assert_eq!(attrs_text(&entry), "0644");
    }
}
