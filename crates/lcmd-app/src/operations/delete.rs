use std::rc::Rc;

use adw::prelude::*;
use lcmd_core::Location;
use libadwaita as adw;

use super::{
    JobName, Operations, QuestionDialog, count_objects_for, delete_skips_confirmation,
    entries_can_be_trashed,
};
use crate::dialogs::question_dialog::wrapping_check;
use crate::i18n::{gettext, ngettext};

impl Operations {
    pub fn delete(self: &Rc<Self>, permanent: bool) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let entries = window.operation_entries(side);
        self.delete_entries(side, entries, permanent);
    }

    /// Deletes `entries` of the panel `side` as Delete does: the policy, the
    /// confirmation (to the trash unless `permanent`), the job. User command
    /// scripts delete through this too.
    pub(crate) fn delete_entries(
        self: &Rc<Self>,
        side: lcmd_core::Side,
        entries: Vec<std::sync::Arc<lcmd_core::Entry>>,
        permanent: bool,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let entries = crate::window::without_nested(entries);
        if entries.is_empty() {
            return;
        }
        let action = if permanent {
            "delete-permanent"
        } else {
            "delete"
        };
        if self.refuse(&window, action, &[window.location(side)]) {
            return;
        }
        // Folders among files: refused before the question.
        if let Some(denial) = window.folders_kept_denial(side, &entries, false) {
            window.show_denial(&denial);
            return;
        }
        if self.ask_about_last_copies(&window, side, &entries, permanent) {
            return;
        }
        self.confirm_delete(&window, side, entries, permanent);
    }

    /// In a result of Find duplicates: one question for the whole delete when
    /// it would take every copy of some files (or every copy is marked, some
    /// of them hidden by a filter). False when there is nothing to ask.
    fn ask_about_last_copies(
        self: &Rc<Self>,
        window: &crate::window::LcmdWindow,
        side: lcmd_core::Side,
        entries: &[std::sync::Arc<lcmd_core::Entry>],
        permanent: bool,
    ) -> bool {
        if !crate::tools::duplicates_view::is_results(&window.location(side)) {
            return false;
        }
        let found = crate::tools::duplicates_view::fully_marked(window, side, entries);
        if found.keepers.is_empty() {
            return false;
        }
        let groups = found.keepers.len() as u64;
        let mut body = Vec::new();
        if found.lost > 0 {
            body.push(ngettext(
                "No copy of the file would be left in 1 group.",
                "No copy of the files would be left in {n} groups.",
                found.lost as u64,
            ));
        }
        if found.hidden > 0 {
            body.push(ngettext(
                "The filter hides marked copies in 1 group. Hidden files are not deleted.",
                "The filter hides marked copies in {n} groups. Hidden files are not deleted.",
                found.hidden as u64,
            ));
        }
        // To the trash, "Delete all" is the whole answer: no second question.
        // A permanent delete still has its own.
        let to_trash = !permanent && self.delete_target(window, side, entries).1;
        if to_trash {
            body.push(ngettext(
                "“Delete all” moves 1 item to the trash.",
                "“Delete all” moves {n} items to the trash.",
                entries.len() as u64,
            ));
        }
        let alert = QuestionDialog::new(
            Some(&ngettext(
                "Every copy is marked in 1 group",
                "Every copy is marked in {n} groups",
                groups,
            )),
            Some(&body.join("\n\n")),
        );
        alert.add_response("cancel", &gettext("Cancel"));
        alert.add_response("all", &gettext("Delete all"));
        alert.add_response("keep", &gettext("Keep one of each"));
        alert.set_response_appearance("all", adw::ResponseAppearance::Destructive);
        alert.set_response_appearance("keep", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("keep"));
        alert.set_close_response("cancel");
        let this = self.clone();
        let entries = entries.to_vec();
        let weak = window.downgrade();
        alert.connect_response(None, move |_, response| {
            let Some(window) = weak.upgrade() else {
                return;
            };
            match response {
                "keep" => crate::tools::duplicates_view::keep(&window, side, &found.keepers),
                "all" if to_trash => this.trash(side, &entries),
                // The question about deleting for good follows. Once this
                // dialog is gone, so that it gets the focus.
                "all" => {
                    let (this, entries) = (this.clone(), entries.clone());
                    glib::idle_add_local_once(move || {
                        this.confirm_delete(&window, side, entries, permanent);
                    });
                }
                _ => {}
            }
        });
        self.alert.set(Some(&alert));
        alert.present(Some(window));
        true
    }

    /// The archive whose members `entries` are (`None`: none, or an archive
    /// changed in place), and whether they can be moved to the trash.
    fn delete_target(
        &self,
        window: &crate::window::LcmdWindow,
        side: lcmd_core::Side,
        entries: &[std::sync::Arc<lcmd_core::Entry>],
    ) -> (Option<(std::path::PathBuf, Vec<std::path::PathBuf>)>, bool) {
        // Reached inside an archive only while its info is unknown; the policy
        // refuses deletion there otherwise. Archives changed in place delete
        // like any file system (permanently).
        let in_place = self.changed_in_place(side);
        let archive_target = entries.first().filter(|_| !in_place).and_then(|entry| {
            let (archive, _) = lcmd_core::ops::archive::archive_container(&entry.location)?;
            entries
                .iter()
                .all(|candidate| {
                    lcmd_core::ops::archive::archive_container(&candidate.location)
                        .is_some_and(|(path, _)| path == archive)
                })
                .then(|| {
                    let members = entries
                        .iter()
                        .filter_map(|candidate| {
                            lcmd_core::ops::archive::archive_container(&candidate.location)
                                .map(|(_, member)| member.to_path_buf())
                        })
                        .collect::<Vec<_>>();
                    (archive.to_path_buf(), members)
                })
        });
        let can_trash = archive_target.is_none()
            && !in_place
            && match window.panel_fs_info(side) {
                // The rows of a virtual folder (search results, duplicates) are
                // files elsewhere: their own file systems decide.
                Some(_) if matches!(window.location(side), Location::Virtual { .. }) => {
                    entries_can_be_trashed(&window.registry(), entries)
                }
                Some(info) => lcmd_core::policy::check(
                    lcmd_core::FsOperation::Trash,
                    &lcmd_core::OpContext::at(&info),
                )
                .is_ok(),
                // Not known yet: structural fallback. Administrator mode has
                // no trash.
                None => {
                    !window.registry().is_elevated()
                        && entries
                            .iter()
                            .all(|entry| matches!(entry.location, Location::Local(_)))
                }
            };
        // `general.use_trash` off: F8 deletes permanently and the dialog does
        // not offer the trash (archive members are always permanent anyway).
        let can_trash = can_trash && window.config_snapshot().general.use_trash;
        (archive_target, can_trash)
    }

    /// Moves `entries` to the trash, without a question.
    fn trash(self: &Rc<Self>, side: lcmd_core::Side, entries: &[std::sync::Arc<lcmd_core::Entry>]) {
        self.submit(
            lcmd_core::Delete::trash(entries.iter().map(|e| e.location.clone()).collect()),
            JobName::new(gettext("Move to trash"), gettext("Moved to trash")),
            side,
            entries.iter().map(|e| e.key()).collect(),
            None,
            false,
        );
    }

    #[allow(clippy::too_many_lines)]
    fn confirm_delete(
        self: &Rc<Self>,
        window: &crate::window::LcmdWindow,
        side: lcmd_core::Side,
        entries: Vec<std::sync::Arc<lcmd_core::Entry>>,
        permanent: bool,
    ) {
        let (archive_target, can_trash) = self.delete_target(window, side, &entries);
        // Read now so a Preferences change applies to the next delete.
        let confirm = window.config_snapshot().general.confirm_delete;
        if delete_skips_confirmation(confirm, permanent, can_trash) {
            self.trash(side, &entries);
            return;
        }
        let names = listed_names(
            entries
                .iter()
                .map(|entry| lcmd_core::shown_name(&entry.name.to_string_lossy()).into_owned()),
        );
        // A file system that says what deleting means there says it instead of
        // lcmd's "permanently".
        let note = (!can_trash && archive_target.is_none())
            .then(|| common_remove_note(&window.registry(), &entries))
            .flatten();
        let body = match &note {
            Some(note) => format!("{names}\n\n{note}"),
            None => names,
        };
        let count = entries.len();
        let heading = if note.is_some() {
            ngettext("Delete 1 item?", "Delete {n} items?", count as u64)
        } else if permanent || !can_trash {
            ngettext(
                "Delete 1 item permanently?",
                "Delete {n} items permanently?",
                count as u64,
            )
        } else {
            ngettext(
                "Move 1 item to the trash?",
                "Move {n} items to the trash?",
                count as u64,
            )
        };
        let alert = QuestionDialog::new(Some(&heading), Some(&body));
        alert.add_response("cancel", &gettext("Cancel"));
        if can_trash {
            alert.add_response("trash", &gettext("Move to trash"));
        }
        alert.add_response(
            "delete",
            &if note.is_some() {
                gettext("Delete")
            } else {
                gettext("Delete permanently")
            },
        );
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        if can_trash && !permanent {
            alert.set_response_appearance("trash", adw::ResponseAppearance::Suggested);
        }
        alert.set_default_response(Some(if permanent || !can_trash {
            "delete"
        } else {
            "trash"
        }));
        alert.set_close_response("cancel");
        // Object stores have no real folders: deleting one deletes every object
        // under its prefix, so say how many (counted in the background).
        let emulated = window.panel_fs_info(side).is_some_and(|info| {
            info.traits.directories == lcmd_core::vfs::DirectoryModel::Emulated
        });
        let counting = (emulated && entries.iter().any(|entry| entry.is_dir_like()))
            .then(lcmd_core::CancelToken::default);
        if let Some(cancel) = &counting {
            count_objects_for(&alert, window, &entries, &body, cancel.clone());
        }
        // F8 only: a permanent delete, and a delete where there is no trash,
        // ask whatever the setting says, so they do not offer to switch it off.
        let always = (can_trash && !permanent).then(|| {
            let check = wrapping_check(&gettext("Always move to the trash and don't ask again"));
            alert.set_extra_child(Some(&check));
            check
        });
        let this = self.clone();
        let weak = window.downgrade();
        alert.connect_response(None, move |_, response| {
            if let Some(cancel) = &counting {
                cancel.cancel();
            }
            let sources = entries.iter().map(|e| e.location.clone()).collect();
            let keys = entries.iter().map(|e| e.key()).collect();
            match response {
                "trash" if archive_target.is_none() => {
                    if always.as_ref().is_some_and(gtk::CheckButton::is_active)
                        && let Some(window) = weak.upgrade()
                        && let Err(error) =
                            window.save_config_setting("general.confirm_delete", &false)
                    {
                        window.show_setting_error(&error);
                    }
                    this.trash(side, &entries);
                }
                "delete" => {
                    if let Some((archive, members)) = archive_target.clone() {
                        *this.next_archive.borrow_mut() = Some(archive.clone());
                        this.submit(
                            lcmd_core::DeleteFromZip::new(archive, members),
                            JobName::new(gettext("Delete"), gettext("Deleted archive entries")),
                            side,
                            keys,
                            None,
                            false,
                        );
                    } else {
                        this.submit(
                            lcmd_core::Delete::permanent(sources),
                            JobName::new(gettext("Delete"), gettext("Deleted")),
                            side,
                            keys,
                            None,
                            false,
                        );
                    }
                }
                _ => {}
            }
        });
        self.alert.set(Some(&alert));
        alert.present(Some(window));
    }

    /// Restores the marked items (or the cursor item) of the trash panel to where
    /// they were deleted from. Conflicts and unsafe original paths are decided by the
    /// job ([`lcmd_core::ops::Restore`]).
    pub fn restore(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let entries = window.operation_entries(side);
        if entries.is_empty() || self.refuse(&window, "restore", &[window.location(side)]) {
            return;
        }
        // The items are named by ids in the trash: the list says where they go.
        if let Some(lcmd_core::PropertyValue::Text(path)) =
            entries[0].extra.get(lcmd_core::trash::APP_TRASH_PATH)
        {
            *self.next_route.borrow_mut() = Some(lcmd_core::Route {
                source: lcmd_core::trash::root(),
                items: entries.len() as u64,
                destination: Some(Location::local(&**path)),
            });
        }
        self.submit(
            lcmd_core::Restore::new(entries.iter().map(|e| e.location.clone()).collect()),
            JobName::new(gettext("Restore"), gettext("Restored")),
            side,
            entries.iter().map(|e| e.key()).collect(),
            None,
            false,
        );
    }

    /// Asks for confirmation (with the number of items), then deletes everything in
    /// the trash of the active panel for good.
    pub fn empty_trash(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        if self.refuse(&window, "empty-trash", &[window.location(side)]) {
            return;
        }
        let sources: Vec<Location> = window
            .state_snapshot()
            .panel(side)
            .active_tab()
            .listing
            .entries
            .iter()
            .map(|entry| entry.location.clone())
            .collect();
        if sources.is_empty() {
            window.notify(crate::window::notice::Notice::new(gettext(
                "The trash is empty",
            )));
            return;
        }
        let count = sources.len() as u64;
        let alert = QuestionDialog::new(
            Some(&gettext("Empty the trash?")),
            Some(&ngettext(
                "1 item will be deleted permanently. This cannot be undone.",
                "{n} items will be deleted permanently. This cannot be undone.",
                count,
            )),
        );
        alert.add_response("cancel", &gettext("Cancel"));
        alert.add_response("empty", &gettext("Empty trash"));
        alert.set_response_appearance("empty", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let this = self.clone();
        alert.connect_response(None, move |_, response| {
            if response == "empty" {
                // Said at the end: there are no panel keys to count.
                this.next_count.set(Some(sources.len()));
                this.submit(
                    lcmd_core::Delete::permanent(sources.clone()),
                    JobName::new(gettext("Empty trash"), gettext("Emptied the trash")),
                    side,
                    Vec::new(),
                    None,
                    false,
                );
            }
        });
        self.alert.set(Some(&alert));
        alert.present(Some(&window));
    }
}

/// What the file system of every one of `entries` says deleting means there,
/// when they all say the same.
fn common_remove_note(
    registry: &lcmd_core::VfsRegistry,
    entries: &[std::sync::Arc<lcmd_core::Entry>],
) -> Option<String> {
    let mut notes = entries.iter().map(|entry| {
        registry
            .resolve(&entry.location)
            .remove_note(&entry.location)
    });
    let first = notes.next()??;
    notes
        .all(|note| note.as_ref() == Some(&first))
        .then_some(first)
}

/// How many names the delete question lists.
const NAMES_SHOWN: usize = 8;

/// The first names, a line each, then how many more there are.
fn listed_names(names: impl ExactSizeIterator<Item = String>) -> String {
    let count = names.len();
    let mut lines: Vec<String> = names.take(NAMES_SHOWN).collect();
    if count > NAMES_SHOWN {
        // Translators: the end of a shortened list of items.
        lines.push(ngettext(
            "and 1 more",
            "and {n} more",
            (count - NAMES_SHOWN) as u64,
        ));
    }
    lines.join("\n")
}
