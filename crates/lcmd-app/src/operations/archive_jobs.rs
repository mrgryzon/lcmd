use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side};
use libadwaita as adw;

use super::destination::{Confirmation, show_live};
use super::{
    JobName, LcmdWindow, Operations, ShowTarget, UNPACK_POLICIES, archives_to_unpack,
    conflict_policy_dropdown, dialog, resolve_path, select_policy, selected_policy,
};
use crate::dialogs::history_entry::{HistoryEntry, remember};
use crate::i18n::{Fill, gettext, ngettext};

/// "Put each archive in its own folder" of the Unpack dialog, and the line
/// that says where the contents of `archives` go as the folder is typed.
fn own_folder_check(
    window: &LcmdWindow,
    archives: &[PathBuf],
    base: &Path,
    target: &gtk::Entry,
    active: bool,
) -> (gtk::CheckButton, gtk::Label) {
    let text = if archives.len() > 1 {
        gettext("Put each archive in its own folder")
    } else {
        gettext("Put the contents in a folder of its own")
    };
    let title = gtk::Label::new(Some(&text));
    title.set_xalign(0.0);
    title.set_wrap(true);
    let check = gtk::CheckButton::new();
    check.set_child(Some(&title));
    check.set_widget_name("unpack-own-folder");
    check.update_property(&[gtk::accessible::Property::Label(&text)]);
    check.set_active(active);
    let destination = gtk::Label::new(None);
    destination.set_widget_name("unpack-destination");
    destination.set_xalign(0.0);
    destination.set_wrap(true);
    destination.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    // Long paths wrap instead of widening the dialog.
    destination.set_max_width_chars(40);
    destination.add_css_class("dim-label");
    destination.add_css_class("caption");
    check.update_relation(&[gtk::accessible::Relation::DescribedBy(&[
        destination.upcast_ref()
    ])]);
    // Only the first is named: the others do not change its name.
    let first = archives[..archives.len().min(1)].to_vec();
    let more = archives.len().saturating_sub(1) as u64;
    let own = {
        let check = check.downgrade();
        move || check.upgrade().is_some_and(|check| check.is_active())
    };
    let typed: Rc<dyn Fn() -> Option<PathBuf>> = {
        let base = base.to_path_buf();
        let target = target.downgrade();
        Rc::new(move || {
            let typed = target.upgrade()?.text();
            (!typed.trim().is_empty()).then(|| resolve_path(&base, &typed))
        })
    };
    let show: Rc<dyn Fn(PathBuf)> = {
        let destination = destination.downgrade();
        let own = own.clone();
        Rc::new(move |shown: PathBuf| {
            let Some(destination) = destination.upgrade() else {
                return;
            };
            let shown = shown.display().to_string();
            destination.set_label(&if own() && more > 0 {
                // Translators: in the Unpack dialog, where the archives go; {folder} is the folder of the first one, {count} the number of the other archives.
                ngettext(
                    "For example {folder}, and {count} more folder",
                    "For example {folder}, and {count} more folders",
                    more,
                )
                .fill(&[("folder", &shown), ("count", &more.to_string())])
            } else {
                // Translators: in the Unpack dialog, where the files of the archive go; {folder} is a path.
                gettext("The contents go into {folder}").fill(&[("folder", &shown)])
            });
        })
    };
    let update = {
        let registry = window.registry();
        // The name of the folder of its own depends on what is there.
        let look: Arc<dyn Fn(&Path) -> PathBuf + Send + Sync> = Arc::new(move |folder| {
            lcmd_core::ops::archive::unpack_folders(&registry, &first, folder)
                .pop()
                .unwrap_or_else(|| folder.to_path_buf())
        });
        let busy = Rc::default();
        let destination = destination.downgrade();
        move || {
            let Some(destination) = destination.upgrade() else {
                return;
            };
            let Some(folder) = typed() else {
                destination.set_label("");
                return;
            };
            show(folder);
            let wanted: Rc<dyn Fn() -> Option<PathBuf>> = {
                let typed = Rc::clone(&typed);
                let own = own.clone();
                Rc::new(move || typed().filter(|_| own()))
            };
            show_live(
                Rc::clone(&busy),
                wanted,
                Arc::clone(&look),
                Rc::clone(&show),
            );
        }
    };
    update();
    let update = Rc::new(update);
    target.connect_changed({
        let update = update.clone();
        move |_| update()
    });
    check.connect_toggled(move |_| update());
    (check, destination)
}

impl Operations {
    #[allow(clippy::too_many_lines)]
    pub fn unpack(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("unpack") {
            return;
        }
        let side = window.active();
        let current = window.location(side);
        let entries = window.operation_entries(side);
        let (archives, selected, title) = if let Some((container, _)) =
            lcmd_core::ops::archive::archive_container(&current)
        {
            let selected = entries
                .iter()
                .filter_map(|entry| lcmd_core::ops::archive::archive_container(&entry.location))
                .filter(|(path, _)| *path == container)
                .map(|(_, member)| member.to_path_buf())
                .collect::<Vec<_>>();
            if entries.is_empty() || selected.is_empty() {
                return;
            }
            (
                vec![container.to_path_buf()],
                Some(selected),
                gettext("Unpack selected entries"),
            )
        } else {
            let (archives, skipped) = archives_to_unpack(&window.registry().archives(), &entries);
            if archives.is_empty() {
                let marked = !window
                    .state_snapshot()
                    .panel(side)
                    .active_tab()
                    .marks
                    .is_empty();
                let message = match entries.as_slice() {
                    // Marks come before the cursor, which may be on an archive.
                    _ if marked => gettext("None of the marked items is an archive"),
                    [entry] => {
                        // Translators: notice when Unpack is used on a file that is not an archive; {name} is the file name.
                        gettext("{name} is not an archive").fill(&[(
                            "name",
                            &lcmd_core::shown_name(&entry.name.to_string_lossy()),
                        )])
                    }
                    _ => gettext("Select an archive to unpack"),
                };
                window.notify(crate::window::notice::Notice::new(message).high());
                return;
            }
            if skipped > 0 {
                // Translators: notice when Unpack skips files that are not archives; {count} is the number of skipped files.
                let message = ngettext(
                    "{count} file is not an archive and is skipped",
                    "{count} files are not archives and are skipped",
                    skipped as u64,
                )
                .fill(&[("count", &skipped.to_string())]);
                window.notify(crate::window::notice::Notice::new(message));
            }
            let title = if archives.len() > 1 {
                gettext("Unpack archives")
            } else {
                gettext("Unpack archive")
            };
            (archives, None, title)
        };
        let target_default = match window.location(side.other()) {
            Location::Local(path) => path,
            _ => std::env::current_dir().unwrap_or_default(),
        };
        let (dialog, content) = dialog(&window, &title);
        let target_field = HistoryEntry::new(&self.unpack_history.borrow());
        let target = target_field.entry().clone();
        target.set_text(&target_default.to_string_lossy());
        target.set_widget_name("unpack-target");
        target.set_placeholder_text(Some(&gettext("Destination folder")));
        content.append(&crate::dialogs::dialog_defaults::caption(
            &gettext("Unpack to"),
            &target,
        ));
        content.append(target_field.widget());
        // Members of one archive have no name of their own to make a folder of.
        let own_folder = selected.is_none().then(|| {
            let check = own_folder_check(
                &window,
                &archives,
                &target_default,
                &target,
                window.config_snapshot().file_ops.unpack_own_folder,
            );
            content.append(&check.0);
            content.append(&check.1);
            check.0
        });
        let policy = conflict_policy_dropdown(UNPACK_POLICIES);
        select_policy(&policy, UNPACK_POLICIES, self.default_policy());
        content.append(&crate::dialogs::dialog_defaults::caption(
            &gettext("If files already exist"),
            &policy,
        ));
        content.append(&policy);
        let error = gtk::Label::new(None);
        error.set_xalign(0.0);
        error.add_css_class("error");
        error.set_visible(false);
        content.append(&error);
        let buttons = crate::dialogs::dialog_defaults::button_row();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let submit = gtk::Button::with_label(&gettext("Unpack"));
        submit.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&submit);
        content.append(&buttons);
        let close = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        let this = self.clone();
        let close = dialog.downgrade();
        let target_field = target.clone();
        let policy_field = policy.clone();
        let error_field = error.clone();
        let confirmation = Confirmation::new(&dialog, &target, &[&submit]);
        submit.connect_clicked(move |_| {
            if target_field.text().trim().is_empty() {
                error_field.set_label(&gettext("Choose a destination folder."));
                error_field.set_visible(true);
                return;
            }
            remember(&this.unpack_history, target_field.text().trim());
            let target_path = resolve_path(&target_default, &target_field.text());
            let conflict_policy = selected_policy(&policy_field, UNPACK_POLICIES);
            let window = this.window.upgrade();
            let own = own_folder.as_ref().is_some_and(gtk::CheckButton::is_active);
            if own_folder.is_some()
                && let Some(window) = &window
                && let Err(error) = window.save_config_setting("file_ops.unpack_own_folder", &own)
            {
                window.show_setting_error(&error);
            }
            // The folders are named once, before any job writes, and off this
            // thread: the destination may be on a computer that does not answer.
            let registry = window.filter(|_| own).map(|window| window.registry());
            let names = (archives.clone(), target_path.clone());
            let this = this.clone();
            let archives = archives.clone();
            let selected = selected.clone();
            let close = close.clone();
            confirmation.run(
                move || {
                    registry.map(|registry| {
                        lcmd_core::ops::archive::unpack_folders(&registry, &names.0, &names.1)
                    })
                },
                move |folders| {
                    // One batch for the user: "apply to all" holds for all of them.
                    let batch = (archives.len() > 1).then(lcmd_core::JobBatch::of_archives);
                    let report = (archives.len() > 1).then(|| {
                        super::unpack_batch::Batch::new(&archives, Location::local(&target_path))
                    });
                    for (index, archive) in archives.iter().enumerate() {
                        let folder = folders.as_ref().and_then(|folders| folders.get(index));
                        let mut operation =
                            lcmd_core::Unpack::new(archive, folder.unwrap_or(&target_path))
                                .with_conflict_policy(conflict_policy);
                        if let Some(batch) = &batch {
                            operation = operation.in_batch(batch);
                        }
                        if folder.is_some() {
                            operation = operation.into_own_folder();
                        }
                        if let Some(selected) = selected.clone() {
                            operation = operation.selected(selected);
                        }
                        // With one archive its new folder is what was made.
                        let made = folder.filter(|_| archives.len() == 1).map(Location::local);
                        this.show_after(Some(ShowTarget {
                            directory: Location::local(&target_path),
                            select: made.clone(),
                        }));
                        let id = this.submit_with(
                            operation,
                            JobName::new(gettext("Unpack"), gettext("Unpacked archive")),
                            side,
                            Vec::new(),
                            None,
                            false,
                            false,
                        );
                        if let Some(job) = this.jobs.borrow_mut().get_mut(&id) {
                            job.reveal = made;
                        }
                        if let Some(report) = &report {
                            this.unpack_batches
                                .borrow_mut()
                                .insert(id, report.member(index));
                        }
                    }
                    if let Some(dialog) = close.upgrade() {
                        dialog.close();
                    }
                },
            );
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &submit);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    pub fn test_archive(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("test-archive") {
            return;
        }
        let side = window.active();
        let archive = window
            .operation_entries(side)
            .iter()
            .find_map(|entry| match &entry.location {
                Location::Local(path) if !entry.is_dir() => Some(path.clone()),
                _ => None,
            })
            .or_else(|| {
                lcmd_core::ops::archive::archive_root(&window.location(side)).map(Path::to_path_buf)
            });
        if let Some(archive) = archive {
            self.submit(
                lcmd_core::TestArchive::new(&archive),
                JobName::new(gettext("Test archive"), gettext("Tested archive")),
                side,
                Vec::new(),
                None,
                false,
            );
        }
    }

    /// Stops a command the policy denies at the current locations (a toast gives
    /// the reason). Falls back to the RAR check while a panel's file-system info is
    /// still unknown, so a read-only archive is never modified.
    pub(super) fn refuse(&self, window: &LcmdWindow, action: &str, locations: &[Location]) -> bool {
        window.refuse_denied_action(action)
            || locations
                .iter()
                .any(|location| self.refuse_read_only_rar(location))
    }

    /// RAR archives can be browsed and extracted but never modified. Shows a toast and returns
    /// true when `location` is inside one, so callers can stop instead of ignoring the key.
    pub(super) fn refuse_read_only_rar(&self, location: &Location) -> bool {
        if !lcmd_core::ops::archive::is_rar_location(location) {
            return false;
        }
        if let Some(window) = self.window.upgrade() {
            // High: replaces a lingering "Copy" toast instead of queueing behind it.
            window.notify(
                // Translators: {message} is a short statement such as "RAR archives are read-only".
                crate::window::notice::Notice::new(
                    gettext("{message}: copy, move, create, rename and delete are not available inside it")
                        .fill(&[("message", &lcmd_core::vfs::rar::READ_ONLY_MESSAGE)]),
                )
                .high(),
            );
        }
        true
    }

    /// Whether the panel on `side` shows an archive changed in place (a FAT
    /// disk image; [`crate::operations::policy_ui::changed_in_place`]), once its info is
    /// known.
    pub(crate) fn changed_in_place(&self, side: Side) -> bool {
        self.shows_archive(side, crate::operations::policy_ui::changed_in_place)
    }

    /// Whether items can be created and renamed one by one in the archive that
    /// the panel on `side` shows ([`crate::operations::policy_ui::changed_inside`]).
    pub(super) fn changed_inside(&self, side: Side) -> bool {
        self.shows_archive(side, crate::operations::policy_ui::changed_inside)
    }

    fn shows_archive(&self, side: Side, which: fn(&lcmd_core::FsInfo) -> bool) -> bool {
        self.window.upgrade().is_some_and(|window| {
            matches!(window.location(side), Location::Archive { .. })
                && window.panel_fs_info(side).is_some_and(|info| which(&info))
        })
    }

    /// Reloads the panels whose folder gets no change notifications, after an
    /// operation changed something. Remote folders (see
    /// [`crate::window::remote_is_watched`]), the insides of archives
    /// that can be changed (disk images, archives of plugins) and the folders of an elevated session
    /// (the helper cannot watch) are such; local folders are watched.
    pub(crate) fn refresh_unwatched_panels(&self, except: Option<Side>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let elevated = window.registry().is_elevated();
        let unwatched = |side: Side| match window.location(side) {
            // The trash: `refresh_trash_panels`, which looks whether it changed.
            location @ Location::Remote { .. } if lcmd_core::trash::is_trash(&location) => false,
            Location::Remote { uri } => !crate::window::remote_is_watched(&uri),
            Location::Archive { .. } => self.changed_inside(side),
            Location::Local(_) => elevated,
            Location::Virtual { .. } => false,
        };
        // Background tabs of such remote folders are stale too; they are
        // reloaded when a visible panel shows one (the operation probably
        // touched it).
        if [Side::Left, Side::Right].into_iter().any(|side| {
            matches!(window.location(side), Location::Remote { uri } if !crate::window::remote_is_watched(&uri))
        }) {
            window.refresh_hidden_remote_tabs();
        }
        let sides: Vec<Side> = [Side::Left, Side::Right]
            .into_iter()
            .filter(|side| Some(*side) != except && unwatched(*side))
            .collect();
        if sides.is_empty() {
            return;
        }
        let active = window.active();
        for side in sides {
            window.dispatch(Msg::SwitchActiveTo(side));
            window.dispatch(Msg::Refresh);
            if matches!(window.location(side), Location::Archive { .. }) {
                window.update_space_info(side, &window.location(side));
            }
        }
        window.dispatch(Msg::SwitchActiveTo(active));
    }
}
