use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::platform::cannot_recycle::CannotRecycle;
use lcmd_core::{AdminCopyOwner, Answer, Blocked, JobId, JobQuestion, JobState, Location};
use libadwaita as adw;

use super::{Operations, QuestionDialog, conflict_choice, conflict_options, format_metadata};
use crate::archives::archive_password::Reply as PasswordReply;
use crate::dialogs::name_field;
use crate::dialogs::question_dialog::wrapping_check;
use crate::i18n::{Fill, gettext, ngettext, pgettext};
use crate::network::MountFailure;
use crate::network::ssh_alias::shown_location;

/// The way back to a job that waits for an answer; remembers that it was given.
struct Reply {
    sender: mpsc::Sender<Answer>,
    answered: Rc<Cell<bool>>,
}

impl Reply {
    fn send(&self, answer: Answer) -> Result<(), mpsc::SendError<Answer>> {
        self.answered.set(true);
        self.sender.send(answer)
    }
}

/// A question that is shown and not answered yet.
pub(super) struct PendingQuestion {
    question: JobQuestion,
    sender: mpsc::Sender<Answer>,
    answered: Rc<Cell<bool>>,
    /// The window it is shown over.
    window: glib::WeakRef<crate::window::LcmdWindow>,
    /// The dialog of a password or certificate question (these are not
    /// [`QuestionDialog`]s, so `questions` does not hold them).
    dialog: RefCell<Option<glib::WeakRef<adw::Dialog>>>,
    /// Set when the question was shown again over another window: closing the
    /// old dialog then answers nothing.
    moved: Rc<Cell<bool>>,
}

impl PendingQuestion {
    #[cfg(test)]
    pub(super) fn dialog(&self) -> Option<glib::WeakRef<adw::Dialog>> {
        self.dialog.borrow().clone()
    }
}

impl Operations {
    /// Whether a question of job `id` is waiting for its answer.
    pub(super) fn question_open(&self, id: JobId) -> bool {
        self.pending_questions
            .borrow()
            .get(&id)
            .is_some_and(|pending| !pending.answered.get())
    }

    /// The window `window` is closing: its unanswered questions are shown again
    /// over `to` (the job keeps waiting on the same reply channel).
    pub(super) fn move_questions(
        &self,
        window: &crate::window::LcmdWindow,
        to: &Rc<Self>,
    ) -> usize {
        let moving: Vec<JobId> = self
            .pending_questions
            .borrow()
            .iter()
            .filter(|(_, pending)| {
                !pending.answered.get() && pending.window.upgrade().as_ref() == Some(window)
            })
            .map(|(id, _)| *id)
            .collect();
        let count = moving.len();
        for id in moving {
            // The old dialog goes away without an answer; what was chosen and
            // typed in it goes along.
            let mut chosen = None;
            if let Some(dialog) = self
                .questions
                .borrow_mut()
                .remove(&id)
                .and_then(|weak| weak.upgrade())
            {
                chosen = conflict_choice::Form::of(&dialog);
                dialog.force_close();
            }
            let Some(pending) = self.pending_questions.borrow_mut().remove(&id) else {
                continue;
            };
            // A password or certificate prompt: its close must not cancel the job.
            pending.moved.set(true);
            let old = pending.dialog.borrow_mut().take();
            if let Some(dialog) = old.and_then(|weak| weak.upgrade()) {
                dialog.force_close();
            }
            to.question(id, &pending.question, pending.sender);
            let shown = to
                .questions
                .borrow()
                .get(&id)
                .and_then(glib::WeakRef::upgrade);
            if let (Some(chosen), Some(dialog)) = (chosen, shown) {
                chosen.restore(&dialog);
            }
        }
        count
    }

    /// Remembers the dialog of a password or certificate question and lets it
    /// move to another main window when its window is closed (see
    /// [`crate::dialogs::take_over`]); over the last window see
    /// [`Operations::window_closing`].
    fn watch_dialog(
        self: &Rc<Self>,
        id: JobId,
        dialog: &adw::Dialog,
        window: &crate::window::LcmdWindow,
    ) {
        if let Some(pending) = self.pending_questions.borrow().get(&id) {
            *pending.dialog.borrow_mut() = Some(dialog.downgrade());
        }
        crate::dialogs::take_over::install(dialog, {
            let this = Rc::downgrade(self);
            let window = window.downgrade();
            move || {
                let (Some(this), Some(window)) = (this.upgrade(), window.upgrade()) else {
                    return false;
                };
                this.window_closing(&window)
            }
        });
    }

    /// Calls `send` once the servers job `id` works with are connected again:
    /// a server that dropped its mount would only fail the retry with "not
    /// mounted". `failed` is the item that failed; the job's folders count too,
    /// as the error may be about the destination. A password question is the
    /// usual one; when it is cancelled, or the server cannot be reached, the
    /// answer is sent all the same and the job asks again.
    fn send_once_connected(
        self: &Rc<Self>,
        id: JobId,
        window: &crate::window::LcmdWindow,
        failed: &Location,
        send: impl FnOnce() + 'static,
    ) {
        let mut locations = vec![failed.clone()];
        if let Some(job) = self.jobs.borrow().get(&id) {
            locations.push(job.directory.clone());
            locations.extend(job.destination.clone());
            if let Some((left, right)) = &job.sync_roots {
                locations.extend([left.clone(), right.clone()]);
            }
        }
        let uris: Vec<String> = locations
            .into_iter()
            .filter_map(|location| match location {
                Location::Remote { uri } if crate::network::is_server_uri(&uri) => Some(uri),
                _ => None,
            })
            .collect();
        if uris.is_empty() {
            send();
            return;
        }
        let this = Rc::downgrade(self);
        let window = window.downgrade();
        glib::spawn_future_local(async move {
            for uri in uris {
                // A connected server needs nothing, so each is asked once.
                if !crate::network::needs_mount(&uri).await {
                    continue;
                }
                let Some(window) = window.upgrade() else {
                    break;
                };
                let (sender, receiver) = async_channel::bounded(1);
                let Some(cancel) =
                    crate::network::mount_server_of(&window, &window, &uri, move |result| {
                        let _ = sender.try_send(result);
                    })
                else {
                    continue;
                };
                // A job that ends meanwhile needs no server any more.
                let watch = this.clone();
                let watcher = glib::timeout_add_local(Duration::from_millis(200), move || {
                    let running = watch.upgrade().is_some_and(|this| {
                        this.jobs
                            .borrow()
                            .get(&id)
                            .is_some_and(|job| !matches!(job.state, JobState::Finished(_)))
                    });
                    if running {
                        glib::ControlFlow::Continue
                    } else {
                        cancel.cancel();
                        glib::ControlFlow::Break
                    }
                });
                let result = receiver.recv().await;
                if let Some(source) = glib::MainContext::default().find_source_by_id(&watcher) {
                    source.destroy();
                }
                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(failure)) => {
                        if matches!(failure, MountFailure::Failed(_) | MountFailure::TimedOut) {
                            window.show_setting_error(&failure.message());
                        }
                        break;
                    }
                    Err(_) => break,
                }
            }
            send();
        });
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn question(
        self: &Rc<Self>,
        id: JobId,
        question: &JobQuestion,
        reply: mpsc::Sender<Answer>,
    ) {
        let Some(window) = self.window.upgrade() else {
            let _ = reply.send(Answer::Abort);
            return;
        };
        let answered = Rc::new(Cell::new(false));
        let moved = Rc::new(Cell::new(false));
        self.pending_questions.borrow_mut().insert(
            id,
            PendingQuestion {
                question: question.clone(),
                sender: reply.clone(),
                answered: answered.clone(),
                window: window.downgrade(),
                dialog: RefCell::new(None),
                moved: moved.clone(),
            },
        );
        let reply = Reply {
            sender: reply,
            answered,
        };
        let progress = self.question_progress(id);
        if let JobQuestion::Password {
            archive,
            wrong,
            can_skip,
        } = question
        {
            // Unlocking an encrypted archive: its own dialog, which checks the
            // password before it closes.
            let check =
                crate::archives::archive_password::archive_check(&window.registry(), archive);
            let done = move |answer: PasswordReply| {
                if moved.get() {
                    return;
                }
                let _ = reply.send(password_answer(answer));
                if let Some(dialog) = &progress {
                    dialog.present();
                }
            };
            let dialog = if *can_skip {
                crate::archives::archive_password::ask_or_skip_archive(
                    &window,
                    archive,
                    *wrong,
                    Some(check),
                    done,
                )
            } else {
                crate::archives::archive_password::ask(
                    &window,
                    archive,
                    *wrong,
                    Some(check),
                    move |password| {
                        done(password.map_or(PasswordReply::Cancel, PasswordReply::Password));
                    },
                )
            };
            self.watch_dialog(id, &dialog, &window);
            return;
        }
        if let JobQuestion::VolumePassword {
            archive,
            wrong,
            kind,
        } = question
        {
            // An encrypted volume, image or folder the job may skip.
            let check =
                crate::archives::archive_password::archive_check(&window.registry(), archive);
            let dialog = crate::archives::archive_password::ask_or_skip(
                &window,
                archive,
                *wrong,
                Some(check),
                *kind,
                move |answer| {
                    if moved.get() {
                        return;
                    }
                    let _ = reply.send(password_answer(answer));
                    if let Some(dialog) = &progress {
                        dialog.present();
                    }
                },
            );
            self.watch_dialog(id, &dialog, &window);
            return;
        }
        if let JobQuestion::Certificate { file, users, again } = question {
            // A file encrypted with EFS: load a certificate (then retry), or
            // skip such files.
            use crate::archives::efs_certificate::Reply;
            let dialog = crate::archives::efs_certificate::ask_or_skip(
                &window,
                window.registry().archives(),
                file,
                users,
                *again,
                move |answer| {
                    if moved.get() {
                        return;
                    }
                    let _ = reply.send(match answer {
                        Reply::Loaded => Answer::Retry,
                        Reply::Skip => Answer::Skip,
                        Reply::Cancel => Answer::Abort,
                    });
                    if let Some(dialog) = &progress {
                        dialog.present();
                    }
                },
            );
            self.watch_dialog(id, &dialog, &window);
            return;
        }
        let mut conflict_files = None;
        let (title, body) = match question {
            JobQuestion::Conflict {
                src,
                dst,
                src_meta,
                dst_meta,
                offers,
            } => {
                conflict_files = Some(both_files(
                    (src, src_meta.as_deref()),
                    (dst, dst_meta.as_deref()),
                ));
                let name = lcmd_core::store::location_name(dst).map_or_else(
                    || dst.to_string(),
                    |name| lcmd_core::shown_name(&name.to_string_lossy()).into_owned(),
                );
                if offers.folders {
                    (
                        // Translators: heading of the question asked when a folder is copied or moved onto a folder of the same name.
                        gettext("Folder already exists"),
                        // Translators: body of that question; {name} is the folder name. "Overwriting" stands for the choices "Merge and overwrite", "Overwrite if newer" and so on of the "Action" drop-down of this dialog.
                        gettext("“{name}” already exists in the destination. Overwriting merges the two folders and is decided for each file inside.")
                            .fill(&[("name", &name)]),
                    )
                } else {
                    (
                        gettext("File already exists"),
                        // Translators: body of the file-conflict dialog; {name} is the file name. The two files are listed below it.
                        gettext("“{name}” already exists in the destination.")
                            .fill(&[("name", &name)]),
                    )
                }
            }
            JobQuestion::NameTaken {
                src,
                dst,
                src_meta,
                dst_meta,
                why,
            } => {
                conflict_files = Some(both_files(
                    (src, src_meta.as_deref()),
                    (dst, dst_meta.as_deref()),
                ));
                let name = lcmd_core::store::location_name(dst).map_or_else(
                    || dst.to_string(),
                    |name| lcmd_core::shown_name(&name.to_string_lossy()).into_owned(),
                );
                let body = match why {
                    // Translators: body of the question asked when a folder is restored from the trash and a folder of that name ({name}) is there again. "Rename" and "Rename existing" are answers of this dialog.
                    Blocked::TrashedFolder => gettext("The folder “{name}” is there again, and the one in the trash cannot be merged into it. Rename one of them to keep both."),
                    // Translators: body of the question asked when a file or folder is copied, moved or restored onto what is of the other kind ({name} is its name). "Rename" and "Rename existing" are answers of this dialog.
                    Blocked::FileOverFolder | Blocked::FolderOverFile => gettext("“{name}” is there already, and a folder and a file cannot replace each other. Rename one of them to keep both."),
                    // Translators: body of the question asked when a file or folder ({name}) is copied or moved onto itself, or onto something else that is being copied. "Rename" is an answer of this dialog.
                    Blocked::Itself => gettext("“{name}” in the destination is part of what is being copied or moved, so it cannot be replaced. Rename the new one to keep both."),
                };
                (
                    // Translators: heading of the question asked when an item cannot be copied, moved or restored from the trash because its name is taken.
                    gettext("Name already taken"),
                    body.fill(&[("name", &name)]),
                )
            }
            JobQuestion::NotPartialCopy { dst, .. } => (
                // Translators: heading of the question asked when "Resume" finds that the file at the destination is not the beginning of the source file.
                gettext("Not a partial copy"),
                // Translators: body of that question; {name} is the file name. Overwrite replaces it with a full copy.
                gettext("“{name}” is not a partial copy of this file, so it cannot be resumed. Overwrite it with a full copy?")
                    .fill(&[(
                        "name",
                        &lcmd_core::store::location_name(dst).map_or_else(
                            || dst.to_string(),
                            |name| lcmd_core::shown_name(&name.to_string_lossy()).into_owned(),
                        ),
                    )]),
            ),
            JobQuestion::Error {
                loc, err, summary, ..
            } => {
                // With a plain sentence, the technical text is in "Details".
                let shown = summary.as_ref().unwrap_or(err);
                let body = crate::plugins::places::readable(&format!("{loc}\n{shown}"));
                (gettext("Operation error"), body)
            }
            JobQuestion::ReadOnlyFolders { loc } => (
                // Translators: heading of the question asked when a folder to delete holds folders without write permission.
                gettext("Delete read-only folders?"),
                // Translators: body of the question asked when a folder to delete holds folders without write permission; {name} is the folder's name.
                gettext("“{name}” contains read-only folders. Delete them anyway?").fill(&[(
                    "name",
                    &lcmd_core::store::location_name(loc).map_or_else(
                        || loc.to_string(),
                        |name| lcmd_core::shown_name(&name.to_string_lossy()).into_owned(),
                    ),
                )]),
            ),
            JobQuestion::NotEnoughSpace {
                destination,
                needed,
                available,
                ..
            } => (
                // Translators: heading of the question asked when a copy or move needs more room than the destination has free.
                gettext("Not enough free space"),
                // Translators: body of that question; {destination} is the folder, {needed} and {free} are sizes such as "4.2 GiB". The sizes are approximate.
                gettext("Not enough free space on {destination}: {needed} needed, {free} free")
                    .fill(&[
                        ("destination", &shown_location(destination)),
                        ("needed", &crate::appearance::size_format::format(*needed)),
                        ("free", &crate::appearance::size_format::format(*available)),
                    ]),
            ),
            JobQuestion::FilesTooLarge {
                destination,
                files,
                count,
                reason,
                ..
            } => (
                // Translators: heading of the question asked before a copy or move starts when some files are too large for the destination file system (FAT stops at 4 GiB per file).
                gettext("Files too large for the destination"),
                too_large_body(destination, files, *count, reason),
            ),
            JobQuestion::NotRecyclable {
                files,
                count,
                reason,
            } => (
                // Translators: heading of the question asked when the trash does not take some of the items to delete.
                gettext("Delete permanently?"),
                not_recyclable_body(files, *count, *reason),
            ),
            JobQuestion::LinksNotStored { link } => (
                // Translators: heading of the question asked when a symbolic link is copied to a place that cannot hold symbolic links (a network place, cloud storage, an archive, a FAT drive).
                gettext("Symbolic links are not supported here"),
                // Translators: body of that question; {name} is the name of the symbolic link. "Copy target" copies the file or folder the link points to, "Skip" leaves the link out.
                gettext("The destination cannot hold symbolic links, so “{name}” cannot be copied as a link. Copy the file or folder it points to instead?")
                    .fill(&[(
                        "name",
                        &lcmd_core::store::location_name(link).map_or_else(
                            || link.to_string(),
                            |name| lcmd_core::shown_name(&name.to_string_lossy()).into_owned(),
                        ),
                    )]),
            ),
            JobQuestion::InvalidName { src, reason, .. } => (
                // Translators: heading of the question asked when a copy, move, unpack or restore meets a name the destination cannot hold.
                gettext("Name not possible here"),
                format!("{}\n\n{reason}", shown_source(src)),
            ),
            JobQuestion::CopyOwner {
                folder,
                folder_owner,
                original_owner,
            } => (
                // Translators: heading of the question asked before a copy or an unpack in administrator mode: which user the new files are to belong to.
                gettext("Who should own the copies?"),
                copy_owner_body(folder, folder_owner, original_owner.as_deref()),
            ),
            JobQuestion::Password { .. }
            | JobQuestion::VolumePassword { .. }
            | JobQuestion::Certificate { .. } => return,
        };
        let alert = QuestionDialog::new(Some(&title), Some(&body));
        let room_question = matches!(
            question,
            JobQuestion::NotEnoughSpace { .. }
                | JobQuestion::FilesTooLarge { .. }
                | JobQuestion::CopyOwner { .. }
        );
        alert.add_response(
            "abort",
            &if room_question {
                gettext("Cancel")
            } else {
                gettext("Abort")
            },
        );
        alert.set_close_response("abort");
        // Closed with the window (or by a click outside): another main window
        // takes the question over and the job goes on.
        alert.set_close_elsewhere({
            let this = Rc::downgrade(self);
            let window = window.downgrade();
            move || {
                let (Some(this), Some(window)) = (this.upgrade(), window.upgrade()) else {
                    return false;
                };
                this.window_closing(&window)
            }
        });
        let apply = gtk::CheckButton::with_label(&gettext("Apply to all"));
        // Sets `file_ops.admin_copy_owner`, which Preferences takes back.
        let always_owner = matches!(question, JobQuestion::CopyOwner { .. })
            .then(|| wrapping_check(&gettext("Always use this answer and don't ask again")));
        let rename = gtk::Entry::new();
        rename.set_placeholder_text(Some(&gettext("New name (blank = automatic)")));
        crate::a11y::label(&rename, &gettext("New name"));
        let rename_parent = match question {
            JobQuestion::Conflict {
                dst: Location::Local(path),
                ..
            }
            | JobQuestion::NameTaken {
                dst: Location::Local(path),
                ..
            } => path.parent().map(Path::to_path_buf),
            _ => None,
        };
        match question {
            JobQuestion::Conflict { .. } | JobQuestion::NameTaken { .. } => {
                alert.add_response("skip", &gettext("Skip"));
                let (choices, preselected) = match question {
                    JobQuestion::Conflict { offers, .. } => (
                        conflict_choice::choices(*offers),
                        // A partial copy is there to be continued.
                        if offers.resume { "resume" } else { "overwrite" },
                    ),
                    JobQuestion::NameTaken { why, .. } => {
                        (conflict_choice::renames(*why), "rename")
                    }
                    _ => unreachable!("only the two questions about a taken name"),
                };
                alert.add_chosen_response(&choices);
                let extra =
                    conflict_options(conflict_files.as_deref().unwrap_or(&[]), &rename, &apply);
                conflict_choice::add(&extra, &rename, &choices, preselected);
                alert.set_extra_child(Some(&extra));
            }
            JobQuestion::NotPartialCopy { .. } => {
                alert.add_response("skip", &gettext("Skip"));
                alert.add_response("overwrite", &gettext("Overwrite"));
                alert.set_response_appearance("overwrite", adw::ResponseAppearance::Destructive);
                apply.set_tooltip_text(Some(&gettext(
                    "Give the same answer for every later file of this operation that is not a partial copy",
                )));
                apply.set_halign(gtk::Align::Start);
                alert.set_extra_child(Some(&apply));
            }
            JobQuestion::InvalidName {
                proposal, rules, ..
            } => {
                alert.add_response("skip", &gettext("Skip"));
                alert.add_response("rename", &gettext("Rename"));
                rename.set_placeholder_text(None);
                rename.set_widget_name("invalid-name-entry");
                rename.set_text(proposal);
                apply.set_label(Some(&gettext("Do this for all names that are refused")));
                apply.set_widget_name("invalid-name-all");
                apply.set_tooltip_text(Some(&gettext(
                    "Rename gives every later one a free name by the same rule; Skip leaves them all out",
                )));
                apply.set_halign(gtk::Align::Start);
                let error = name_field::error_label("invalid-name-error");
                let extra = gtk::Box::new(gtk::Orientation::Vertical, 12);
                extra.append(&crate::dialogs::dialog_defaults::caption(
                    &gettext("New name"),
                    &rename,
                ));
                extra.append(&rename);
                extra.append(&error);
                extra.append(&apply);
                alert.set_extra_child(Some(&extra));
                let rules = rules.clone();
                let answer_with = alert.downgrade();
                name_field::watch(
                    &rename,
                    &error,
                    move |name| {
                        lcmd_core::name_problem(name, None, false).or_else(|| {
                            rules
                                .validate(name)
                                .err()
                                .map(|problem| problem.to_string())
                        })
                    },
                    move |valid| {
                        if let Some(alert) = answer_with.upgrade() {
                            alert.set_response_enabled("rename", valid);
                        }
                    },
                );
            }
            JobQuestion::Error {
                err,
                summary,
                can_retry,
                ..
            } => {
                alert.add_response("skip", &gettext("Skip"));
                if *can_retry {
                    alert.add_response("retry", &gettext("Retry"));
                }
                apply.set_label(Some(&gettext("Apply to all errors of this kind")));
                apply.set_tooltip_text(Some(&gettext(
                    "Skip skips every later error of this kind in this operation; Retry retries each such item once more",
                )));
                apply.set_halign(gtk::Align::Start);
                if summary.is_some() {
                    let extra = gtk::Box::new(gtk::Orientation::Vertical, 12);
                    extra.append(&technical_details(&crate::plugins::places::readable(err)));
                    extra.append(&apply);
                    alert.set_extra_child(Some(&extra));
                } else {
                    alert.set_extra_child(Some(&apply));
                }
            }
            JobQuestion::ReadOnlyFolders { .. } => {
                alert.add_response("skip", &gettext("Skip"));
                // Translators: answer of the question about read-only folders inside a folder to delete.
                alert.add_response("delete", &pgettext("read-only folders", "Delete"));
                alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
                apply.set_tooltip_text(Some(&gettext(
                    "Give the same answer for every later folder of this operation",
                )));
                apply.set_halign(gtk::Align::Start);
                alert.set_extra_child(Some(&apply));
            }
            JobQuestion::NotEnoughSpace { moving, .. } => {
                alert.add_response(
                    "anyway",
                    &if *moving {
                        // Translators: answer of the question about too little free space: move although the destination may not have enough room.
                        gettext("Move anyway")
                    } else {
                        // Translators: answer of the question about too little free space: copy although the destination may not have enough room.
                        gettext("Copy anyway")
                    },
                );
            }
            JobQuestion::FilesTooLarge { .. } => {
                // Translators: answer of the question about files that are too large for the destination: carry on without those files.
                alert.add_response("skip", &gettext("Skip those files"));
            }
            JobQuestion::NotRecyclable { .. } => {
                // One question for all of them: no "Apply to all".
                alert.add_response("skip", &gettext("Skip"));
                alert.add_response("delete", &gettext("Delete permanently"));
                alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            }
            JobQuestion::LinksNotStored { .. } => {
                alert.add_response("skip", &gettext("Skip"));
                // Translators: answer of the question about symbolic links the destination cannot hold: copy the file or folder the link points to.
                alert.add_response("copy_targets", &gettext("Copy target"));
                apply.set_tooltip_text(Some(&gettext(
                    "Give the same answer for every later symbolic link of this operation",
                )));
                apply.set_halign(gtk::Align::Start);
                alert.set_extra_child(Some(&apply));
            }
            JobQuestion::CopyOwner { .. } => {
                // Translators: answer of the question which user the copies are to belong to: the owner of the folder they are copied to. The other answer is "Original owner".
                alert.add_response("target_owner", &gettext("Folder's owner"));
                // Translators: answer of the question which user the copies are to belong to: the owner of the files that are copied. The other answer is "Folder's owner".
                alert.add_response("original_owner", &pgettext("answer", "Original owner"));
                alert.set_extra_child(always_owner.as_ref());
            }
            JobQuestion::Password { .. }
            | JobQuestion::VolumePassword { .. }
            | JobQuestion::Certificate { .. } => {}
        }
        // Enter takes the non-destructive answer; Escape aborts. Typing a new
        // name in the conflict form makes Enter answer "Rename" instead.
        let fallback = match question {
            JobQuestion::Error {
                can_retry: true, ..
            } => "retry",
            // Cancelling is safe; going on is a choice.
            _ if room_question => "abort",
            _ => "skip",
        };
        alert.set_response_appearance(fallback, adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some(fallback));
        // With a new name typed for a rename, Enter gives that answer.
        if matches!(
            question,
            JobQuestion::Conflict { .. } | JobQuestion::NameTaken { .. }
        ) {
            conflict_choice::watch(&alert, &rename, fallback);
        }
        if let JobQuestion::InvalidName { proposal, .. } = question {
            // Typing another name makes Enter answer "Rename".
            let untouched = proposal.clone();
            rename.set_activates_default(true);
            let alert = alert.downgrade();
            rename.connect_changed(move |entry| {
                if let Some(alert) = alert.upgrade() {
                    let typed = entry.text() != untouched.as_str();
                    alert.set_default_response(Some(if typed { "rename" } else { fallback }));
                }
            });
        }
        let refused_name = matches!(question, JobQuestion::InvalidName { .. });
        // A retry connects a server that dropped the mount again first.
        let failed = match question {
            JobQuestion::Error { loc, .. } => Some(loc.clone()),
            _ => None,
        };
        let this = Rc::downgrade(self);
        let origin = window.downgrade();
        let once = Rc::new(Cell::new(false));
        alert.connect_response(None, move |_, response| {
            if once.replace(true) {
                return;
            }
            let answer = match response {
                "skip" => Answer::Skip,
                "newer" => Answer::OverwriteOlder,
                "smaller" => Answer::OverwriteSmaller,
                "larger" => Answer::OverwriteLarger,
                "same" => Answer::SkipSame,
                "resume" => Answer::Resume,
                "rename" if refused_name => Answer::Rename(rename.text().to_string()),
                "rename" | "rename_existing" => {
                    let name = rename.text().to_string();
                    // A taken name is found below.
                    if name.contains(['/', '\\']) || name == "." || name == ".." {
                        Answer::Abort
                    } else if response == "rename" {
                        Answer::Rename(name)
                    } else {
                        Answer::RenameExisting(name)
                    }
                }
                "overwrite" => Answer::Overwrite,
                "retry" | "anyway" => Answer::Retry,
                "delete" => Answer::Delete,
                "copy_targets" => Answer::CopyTargets,
                "target_owner" => Answer::TargetOwner,
                "original_owner" => Answer::OriginalOwner,
                _ => Answer::Abort,
            };
            let answer = if apply.is_active()
                && !matches!(answer, Answer::Abort)
                && (refused_name
                    || !matches!(&answer, Answer::Rename(name) | Answer::RenameExisting(name) if !name.is_empty()))
            {
                Answer::ApplyToAll(Box::new(answer))
            } else {
                answer
            };
            let owner = match answer {
                Answer::TargetOwner => Some(AdminCopyOwner::TargetFolder),
                Answer::OriginalOwner => Some(AdminCopyOwner::Original),
                _ => None,
            };
            if let Some(owner) = owner
                && always_owner
                    .as_ref()
                    .is_some_and(gtk::CheckButton::is_active)
                && let Some(window) = origin.upgrade()
                && let Err(error) =
                    window.save_config_setting("file_ops.admin_copy_owner", &owner.as_str())
            {
                window.show_setting_error(&error);
            }
            // Answered now, also while the server is being connected.
            reply.answered.set(true);
            let new_name = match &answer {
                Answer::Rename(name) | Answer::RenameExisting(name)
                    if !refused_name && !name.is_empty() =>
                {
                    rename_parent.as_ref().map(|parent| parent.join(name))
                }
                _ => None,
            };
            let sender = reply.sender.clone();
            let progress = progress.clone();
            let retried = match &answer {
                Answer::ApplyToAll(inner) => **inner == Answer::Retry,
                other => *other == Answer::Retry,
            };
            let send = move |answer: Answer| {
                let _ = sender.send(answer);
                if let Some(dialog) = &progress {
                    dialog.present();
                }
            };
            // A taken name stops the job. It is looked up off the main thread:
            // the folder may be on a computer that is off.
            if let Some(path) = new_name {
                crate::places::navigation::answer_within(
                    crate::places::navigation::LOCAL_ANSWER,
                    move || {
                        crate::operations::destination::held();
                        std::fs::symlink_metadata(path).is_ok()
                    },
                    move |taken| send(if taken { Answer::Abort } else { answer }),
                );
                return;
            }
            match (&failed, this.upgrade(), origin.upgrade()) {
                (Some(failed), Some(this), Some(window)) if retried => {
                    this.send_once_connected(id, &window, failed, move || send(answer));
                }
                _ => send(answer),
            }
        });
        self.alert.set(Some(&alert));
        self.questions.borrow_mut().insert(id, alert.downgrade());
        alert.limit_width(window.width());
        alert.present(Some(&window));
    }

    pub(super) fn question_progress(&self, id: JobId) -> Option<gtk::Window> {
        let progress = self
            .progress
            .borrow()
            .as_ref()
            .filter(|(current, dialog)| {
                // The window of a job that waits for this one would cover the
                // question too, and take its keys.
                dialog.is_visible()
                    && (*current == id
                        || (self.jobs.borrow().get(current))
                            .is_some_and(|job| job.state == JobState::Queued))
            })
            .map(|(_, dialog)| dialog.clone());
        if let Some(dialog) = &progress {
            dialog.set_visible(false);
        }
        progress
    }

    /// The confirmation dialog of the last command, while it is shown.
    pub(crate) fn test_alert(&self) -> Option<QuestionDialog> {
        self.alert
            .upgrade()
            .filter(gtk::prelude::WidgetExt::is_mapped)
    }
}

/// The technical text of an error behind "Details": selectable, with a
/// button that copies it.
fn technical_details(text: &str) -> gtk::Expander {
    let label = gtk::Label::new(Some(text));
    label.set_widget_name("error-details-text");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_selectable(true);
    // As the message above it: not a Tab stop (see `QuestionDialog`).
    label.set_can_focus(false);
    label.add_css_class("monospace");
    let copy = gtk::Button::with_label(&gettext("Copy"));
    copy.set_widget_name("error-details-copy");
    copy.set_halign(gtk::Align::Start);
    let copied = text.to_owned();
    copy.connect_clicked(move |button| button.clipboard().set_text(&copied));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_top(6);
    content.append(&label);
    content.append(&copy);
    let expander = gtk::Expander::new(Some(&gettext("Details")));
    expander.set_widget_name("error-details");
    expander.set_child(Some(&content));
    expander
}

/// What the job is told about the answer of a password dialog.
fn password_answer(reply: PasswordReply) -> Answer {
    match reply {
        PasswordReply::Password(password) => Answer::Password(password),
        PasswordReply::Skip => Answer::Skip,
        PasswordReply::SkipAll => Answer::ApplyToAll(Box::new(Answer::Skip)),
        PasswordReply::Cancel => Answer::Abort,
    }
}

/// The body of the question whom the copies are to belong to: both owners.
fn copy_owner_body(folder: &Location, folder_owner: &str, original: Option<&str>) -> String {
    let name = lcmd_core::store::location_name(folder).map_or_else(
        || folder.to_string(),
        |name| lcmd_core::shown_name(&name.to_string_lossy()).into_owned(),
    );
    let owners = match original {
        // Translators: {folder} is the name of the folder that files are copied or unpacked into, {folder_owner} the user it belongs to, {original_owner} the user that files to be copied belong to: names such as "alice", "user number 1001" or "the administrator (root)".
        Some(original_owner) => gettext("The folder “{folder}” belongs to {folder_owner}. Items to be copied belong to {original_owner}.")
            .fill(&[
                ("folder", &name),
                ("folder_owner", &folder_owner),
                ("original_owner", &original_owner),
            ]),
        // Translators: {folder} is the name of the folder that files are copied or unpacked into, {folder_owner} the user it belongs to: a name such as "alice" or "the administrator (root)". "Original owner" is an answer of this dialog.
        None => gettext("The folder “{folder}” belongs to {folder_owner}. Whom the items to be copied belong to is not known; with “Original owner” the copies belong to the administrator (root).")
            .fill(&[("folder", &name), ("folder_owner", &folder_owner)]),
    };
    format!(
        "{owners}\n\n{}",
        // Translators: end of the question which user the copies are to belong to.
        gettext(
            "The answer holds for the whole operation. It can be chosen for good in Preferences > File operations."
        )
    )
}

/// The body of the question about files the destination cannot store: what
/// is wrong, then the first of the files.
fn too_large_body(
    destination: &Location,
    files: &[Location],
    count: usize,
    reason: &str,
) -> String {
    let n = count as u64;
    let summary = ngettext(
        // Translators: {count} is 1; {destination} is the folder; {reason} says why, for example "FAT file systems cannot store files larger than 4 GiB".
        "{count} file cannot be stored on {destination}: {reason}.",
        // Translators: {count} is a number above 1; {destination} is the folder; {reason} says why, for example "FAT file systems cannot store files larger than 4 GiB".
        "{count} files cannot be stored on {destination}: {reason}.",
        n,
    )
    .fill(&[
        ("count", &count.to_string()),
        ("destination", &destination.to_string()),
        ("reason", &reason),
    ]);
    with_names(summary, files, count)
}

/// The body of the question about items the Recycle Bin does not take.
fn not_recyclable_body(files: &[Location], count: usize, reason: CannotRecycle) -> String {
    let summary = ngettext(
        // Translators: {count} is 1; {reason} is a sentence such as "There is no trash for this location."
        "{count} item cannot be moved to the trash. {reason} If it is deleted permanently, it cannot be restored.",
        // Translators: {count} is a number above 1; {reason} is a sentence such as "There is no trash for this location."
        "{count} items cannot be moved to the trash. {reason} If they are deleted permanently, they cannot be restored.",
        count as u64,
    )
    .fill(&[
        ("count", &count.to_string()),
        ("reason", &reason.explanation()),
    ]);
    with_names(summary, files, count)
}

/// `summary`, then the names of `files`, the first of `count`.
fn with_names(summary: String, files: &[Location], count: usize) -> String {
    let mut body = summary;
    body.push('\n');
    for file in files {
        body.push('\n');
        body.push_str(&lcmd_core::store::location_name(file).map_or_else(
            || file.to_string(),
            |name| lcmd_core::shown_name(&name.to_string_lossy()).into_owned(),
        ));
    }
    let more = count.saturating_sub(files.len());
    if more > 0 {
        body.push_str("\n\n");
        body.push_str(
            &ngettext(
                // Translators: {count} is 1; follows a list of file names.
                "and {count} more file",
                // Translators: {count} is a number above 1; follows a list of file names.
                "and {count} more files",
                more as u64,
            )
            .fill(&[("count", &more.to_string())]),
        );
    }
    body
}

/// The rows of a question about a taken name: both sides with their metadata.
fn both_files(
    (src, src_meta): (&Location, Option<&str>),
    (dst, dst_meta): (&Location, Option<&str>),
) -> Vec<(String, String, String)> {
    vec![
        (
            gettext("Source"),
            shown_source(src),
            format_metadata(src_meta),
        ),
        (
            gettext("Destination"),
            lcmd_core::shown_name(&shown_location(dst)).into_owned(),
            format_metadata(dst_meta),
        ),
    ]
}

/// The source of a question. An item of the trash is named by the file that
/// holds its record there, which says nothing to anyone: "Trash" does.
fn shown_source(source: &Location) -> String {
    if lcmd_core::trash::is_trash(source) {
        gettext("Trash")
    } else {
        lcmd_core::shown_name(&shown_location(source)).into_owned()
    }
}
