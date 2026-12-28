//! The properties editor: one dialog for the selected items with the pages
//! General, Permissions, File system and Details (file metadata).
//!
//! The editor shows the state read from the panel's entries and edits a copy of
//! the core's [`PermissionSummary`]; Apply turns the difference into one
//! [`ChangeAttributes`] job (progress and per-item errors come from the job UI)
//! and closes the editor, so the panels show the new state after their refresh.
//! Renaming is separate: the name row has its own apply button and uses the
//! rename operation at once. Escape or Cancel with unapplied edits asks
//! "Discard changes?".
//!
//! Everything that can block (accounts, file system details, metadata, folder
//! sizes) runs on worker threads through [`spawn`] and is delivered to the main
//! loop; a closed editor drops late results.

#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;

mod details;
mod filesystem;
mod general;
mod permissions;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::perms::{self, EditableAttributes, PermissionSummary};
use lcmd_core::policy::{Denial, DenialCode};
use lcmd_core::{CancelToken, Entry, EntryKey, Location, Side};
use libadwaita as adw;

use crate::i18n::gettext;

use crate::window::LcmdWindow;

/// The page the editor opens on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    General,
    Permissions,
}

/// What the pages share.
pub(crate) struct Context {
    pub window: glib::WeakRef<LcmdWindow>,
    pub side: Side,
    /// The items; the first one's location changes after a rename.
    pub entries: RefCell<Vec<Entry>>,
    pub editable: EditableAttributes,
    pub summary: PermissionSummary,
    pub size_units: lcmd_core::SizeFormat,
    /// Cancels the folder size calculation (and is cancelled when the editor
    /// closes).
    pub cancel: CancelToken,
    /// A rename is typed but not applied.
    pub name_pending: Cell<bool>,
    /// The permission edits differ from the items' state.
    pub perms_dirty: Cell<bool>,
    /// The permission edits can be applied (the typed time is valid, …).
    pub perms_valid: Cell<bool>,
    listeners: RefCell<Vec<Box<dyn Fn()>>>,
}

impl Context {
    /// Tells the editor that an edit happened: the buttons and the close
    /// confirmation follow the state.
    pub fn changed(&self) {
        for listener in self.listeners.borrow().iter() {
            listener();
        }
    }

    pub fn first(&self) -> Entry {
        self.entries.borrow()[0].clone()
    }

    pub fn locations(&self) -> Vec<Location> {
        self.entries
            .borrow()
            .iter()
            .map(|entry| entry.location.clone())
            .collect()
    }

    pub fn single(&self) -> bool {
        self.entries.borrow().len() == 1
    }

    pub fn format_size(&self, bytes: u64) -> String {
        self.size_units.format(bytes)
    }
}

/// Runs `work` on a worker thread and `done` with its result on the main loop.
pub(crate) fn spawn<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    let handle = gio::spawn_blocking(work);
    glib::spawn_future_local(async move {
        if let Ok(value) = handle.await {
            done(value);
        }
    });
}

/// A read-only row: title, selectable value (copyable), no markup.
pub(crate) fn info_row(title: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_title(title);
    row.set_use_markup(false);
    row.set_subtitle(value);
    row.set_subtitle_selectable(true);
    row.add_css_class("property");
    row
}

/// A page: scrolled, centred column of groups.
pub(crate) fn page(content: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(560);
    clamp.set_child(Some(content));
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
    scrolled.set_vexpand(true);
    scrolled.set_child(Some(&clamp));
    scrolled
}

pub(crate) fn column() -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 18);
    column.set_margin_top(12);
    column.set_margin_bottom(12);
    column.set_margin_start(12);
    column.set_margin_end(12);
    column
}

/// Opens the editor for `entries` (the active panel's selection or cursor
/// item) on `page`.
#[allow(clippy::too_many_lines)]
pub(crate) fn open(window: &LcmdWindow, entries: Vec<Entry>, side: Side, page: Page) {
    if entries.is_empty() {
        return;
    }
    let info = window.panel_fs_info(side);
    let editable = info.as_deref().map_or_else(unavailable, perms::editable);
    let summary = PermissionSummary::of(&entries, editable.model);
    let ctx = Rc::new(Context {
        window: window.downgrade(),
        side,
        entries: RefCell::new(entries),
        editable,
        summary,
        size_units: window.config_snapshot().general.size_units,
        cancel: CancelToken::default(),
        name_pending: Cell::new(false),
        perms_dirty: Cell::new(false),
        perms_valid: Cell::new(true),
        listeners: RefCell::new(Vec::new()),
    });

    let dialog = adw::Dialog::new();
    dialog.set_widget_name("properties-dialog");
    dialog.set_content_width(crate::dialogs::dialog_defaults::LARGE_WIDTH);
    dialog.set_content_height(700);

    let title = adw::WindowTitle::new("", "");
    let stack = adw::ViewStack::new();
    stack.set_widget_name("properties-stack");
    let general = general::build(&ctx, {
        // Weak: the row that calls this is in the dialog.
        let (title, dialog) = (title.downgrade(), dialog.downgrade());
        let ctx = ctx.clone();
        move || {
            if let (Some(title), Some(dialog)) = (title.upgrade(), dialog.upgrade()) {
                title.set_title(&title_of(&ctx));
                dialog.set_title(&title_of(&ctx));
            }
        }
    });
    stack.add_titled_with_icon(
        &general,
        Some("general"),
        &gettext("General"),
        "document-properties-symbolic",
    );
    let permissions = permissions::build(&ctx);
    stack.add_titled_with_icon(
        &permissions.widget,
        Some("permissions"),
        &gettext("Permissions"),
        "changes-allow-symbolic",
    );
    let fs_page = filesystem::build(&ctx);
    stack.add_titled_with_icon(
        &fs_page,
        Some("filesystem"),
        &gettext("File system"),
        "drive-harddisk-symbolic",
    );
    if let Some(details) = details::build(&ctx) {
        let child = stack.add_titled_with_icon(
            &details.widget,
            Some("details"),
            &gettext("Details"),
            "text-x-generic-symbolic",
        );
        details.attach(&child);
    }
    stack.set_visible_child_name(match page {
        Page::General => "general",
        Page::Permissions => "permissions",
    });

    title.set_title(&title_of(&ctx));
    // The dialog's own title is its accessible name; the header shows the
    // window title widget instead.
    dialog.set_title(&title_of(&ctx));
    title.set_subtitle(&general::kind_summary(&ctx));
    let header = adw::HeaderBar::new();
    header.set_show_start_title_buttons(false);
    header.set_show_end_title_buttons(false);
    header.set_title_widget(Some(&title));
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    cancel.set_widget_name("properties-cancel");
    header.pack_start(&cancel);
    let apply = gtk::Button::with_label(&gettext("Apply"));
    apply.set_widget_name("properties-apply");
    apply.add_css_class("suggested-action");
    apply.set_sensitive(false);
    apply.set_tooltip_text(Some(&gettext("Apply the changes on the Permissions page")));
    header.pack_end(&apply);

    let switcher = adw::ViewSwitcherBar::new();
    switcher.set_stack(Some(&stack));
    switcher.set_reveal(true);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&stack));
    view.add_bottom_bar(&switcher);
    dialog.set_child(Some(&view));
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &apply);

    // Buttons and close confirmation follow the edits.
    {
        // Weak: the context holds this listener, and the button the context.
        let weak = Rc::downgrade(&ctx);
        let (apply, dialog) = (apply.downgrade(), dialog.downgrade());
        ctx.listeners.borrow_mut().push(Box::new(move || {
            let (Some(ctx), Some(apply), Some(dialog)) =
                (weak.upgrade(), apply.upgrade(), dialog.upgrade())
            else {
                return;
            };
            apply.set_sensitive(ctx.perms_dirty.get() && ctx.perms_valid.get());
            dialog.set_can_close(!(ctx.perms_dirty.get() || ctx.name_pending.get()));
            crate::window::logout::changed();
        }));
    }
    {
        let dialog = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let ctx = ctx.clone();
        let dialog_weak = dialog.downgrade();
        let weak_window = window.downgrade();
        dialog.connect_close_attempt(move |_| {
            let (Some(dialog), Some(window)) = (dialog_weak.upgrade(), weak_window.upgrade())
            else {
                return;
            };
            let _ = &ctx;
            confirm_discard(&window, &dialog);
        });
    }
    {
        let ctx = ctx.clone();
        dialog.connect_closed(move |_| {
            ctx.cancel.cancel();
            crate::window::logout::changed();
        });
    }
    {
        let ctx = ctx.clone();
        let permissions = permissions.clone();
        let dialog = dialog.downgrade();
        apply.connect_clicked(move |_| {
            let Some(operation) = permissions.operation() else {
                return;
            };
            let (Some(window), Some(dialog)) = (ctx.window.upgrade(), dialog.upgrade()) else {
                return;
            };
            let keys: Vec<EntryKey> = ctx.entries.borrow().iter().map(Entry::key).collect();
            window
                .operations()
                .change_attributes(operation, ctx.side, keys);
            dialog.set_can_close(true);
            dialog.close();
        });
    }
    // Start on the first field of the page shown, not on Cancel in the header
    // bar; without one, on the page switcher.
    let first = match page {
        Page::General => find(general.upcast_ref(), &|widget| {
            widget.widget_name() == "properties-name" && widget.is_sensitive()
        }),
        Page::Permissions => find(permissions.widget.upcast_ref(), &|widget| {
            widget.is::<gtk::CheckButton>() && widget.is_sensitive()
        }),
    };
    if let Some(field) = first {
        crate::dialogs::dialog_defaults::initial_focus(&dialog, &field);
    } else {
        dialog.connect_map(move |_| {
            let switcher = switcher.clone();
            glib::idle_add_local_once(move || {
                switcher.child_focus(gtk::DirectionType::TabForward);
            });
        });
    }
    dialog.present(Some(window));
}

/// The first widget below `root` (or `root` itself) that is `wanted`.
fn find(root: &gtk::Widget, wanted: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
    if wanted(root) {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, wanted) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

fn title_of(ctx: &Context) -> String {
    let entries = ctx.entries.borrow();
    if entries.len() == 1 {
        lcmd_core::shown_name(&entries[0].name.to_string_lossy()).into_owned()
    } else {
        lcmd_core::plural::plural_len(entries.len(), "1 item", "{n} items")
    }
}

/// Asks whether to drop unapplied edits; the dialog closes on "Discard".
fn confirm_discard(window: &LcmdWindow, dialog: &adw::Dialog) {
    let alert = crate::dialogs::question_dialog::QuestionDialog::new(
        Some(&gettext("Discard changes?")),
        Some(&gettext("The changes have not been applied.")),
    );
    alert.add_responses(&[
        ("keep", &gettext("Keep editing")),
        ("discard", &gettext("Discard")),
    ]);
    alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("keep"));
    alert.set_close_response("keep");
    let dialog = dialog.downgrade();
    alert.connect_response(None, move |_, response| {
        if response == "discard"
            && let Some(dialog) = dialog.upgrade()
        {
            dialog.set_can_close(true);
            dialog.close();
        }
    });
    alert.present(Some(window));
}

fn unavailable() -> EditableAttributes {
    let denial = || Denial {
        code: DenialCode::Unsupported,
        reason: gettext("The file system is still being examined"),
    };
    EditableAttributes {
        model: lcmd_core::PermissionModel::None,
        permissions: Err(denial()),
        ownership: Err(denial()),
        times: Err(denial()),
        windows_attributes: Err(denial()),
    }
}

/// A group of rows with a title and an optional description.
pub(crate) fn group(title: &str, description: Option<&str>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    if !title.is_empty() {
        group.set_title(title);
    }
    if let Some(description) = description {
        // The description is markup, reasons may quote a name.
        group.set_description(Some(&glib::markup_escape_text(description)));
    }
    group
}
