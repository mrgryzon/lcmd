//! The dialog of a form that a command of a plugin shows. Its heading is the
//! command's title and the line below names the plugin, both written by lcmd,
//! so that a form cannot pass for a question of lcmd; every text of the plugin
//! is plain text.
//!
//! A window shows one such dialog at a time, the next one when it is closed.
//! The dialog closes without an answer when the job or the plugin ends
//! (`cancel`) and with its window.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::plugins::protocol::form::FormReply;
use lcmd_core::plugins::{FormQuestion, clean_text};
use lcmd_core::vfs::CancelToken;
use libadwaita as adw;
use libadwaita::prelude::*;

use super::form::{FieldForm, FormContent, Look};
use crate::dialogs::dialog_defaults::{
    FORM_WIDTH, initial_focus, keep_in, scrolled_form, set_dialog_default,
};
use crate::i18n::{Fill as _, gettext};
use crate::window::LcmdWindow;

/// How often a waiting or shown form looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(100);

thread_local! {
    /// The forms that are shown or wait, in the order they came.
    static TURNS: RefCell<Vec<(glib::WeakRef<LcmdWindow>, u64)>> =
        const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

/// The place of a form among those of its window; leaves it when dropped.
struct Turn(u64);

impl Turn {
    fn take(window: &LcmdWindow) -> Self {
        let number = NEXT.get();
        NEXT.set(number + 1);
        TURNS.with_borrow_mut(|turns| turns.push((window.downgrade(), number)));
        Self(number)
    }

    fn has_come(&self, window: &LcmdWindow) -> bool {
        TURNS.with_borrow(|turns| {
            turns
                .iter()
                .find(|(other, _)| other.upgrade().as_ref() == Some(window))
                .is_some_and(|(_, number)| *number == self.0)
        })
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        TURNS.with_borrow_mut(|turns| turns.retain(|(_, number)| *number != self.0));
    }
}

fn is_wanted(window: &LcmdWindow, cancel: &CancelToken) -> bool {
    !cancel.is_cancelled() && crate::window::session_windows::open_windows().contains(window)
}

struct Built {
    dialog: adw::Dialog,
    fields: FieldForm,
    cancel: gtk::Button,
    ok: gtk::Button,
}

/// The dialog of `question`, not shown yet.
fn build(question: &FormQuestion) -> Built {
    let request = &question.request;
    let title = clean_text(&question.command);
    let plugin = clean_text(&question.plugin);
    let (dialog, content, footer) = scrolled_form(&title, FORM_WIDTH);
    dialog.set_widget_name("plugin-form");

    let line = |text: &str, name: &str| {
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_widget_name(name);
        content.append(&label);
        label
    };
    // Translators: under the heading of a form a plugin shows; {plugin} is its name.
    let by = line(
        &gettext("Plugin “{plugin}”").fill(&[("plugin", &plugin)]),
        "plugin-form-plugin",
    );
    by.add_css_class("dim-label");
    let mut described: Vec<gtk::Label> = vec![by];
    if !request.text.is_empty() {
        described.push(line(&request.text, "plugin-form-text"));
    }
    let texts: Vec<&gtk::Accessible> = described.iter().map(Cast::upcast_ref).collect();
    dialog
        .upcast_ref::<gtk::Widget>()
        .update_relation(&[gtk::accessible::Relation::DescribedBy(&texts)]);

    let start = question.start();
    let form = FieldForm::new(&FormContent {
        look: Look::Labelled,
        plugin: &question.plugin,
        language: &super::language(),
        fields: &request.form.fields,
        groups: &request.form.groups,
        values: &start,
        errors: &request.errors,
    });
    content.append(form.widget());
    keep_in(&dialog, form.clone());

    // Wraps in a narrow window, where the plugin's button text may be long.
    let row = adw::WrapBox::new();
    row.set_child_spacing(6);
    row.set_line_spacing(6);
    row.set_align(1.0);
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    cancel.set_widget_name("plugin-form-cancel");
    let ok = request
        .ok
        .as_deref()
        .map_or_else(|| gettext("Continue"), clean_text);
    let text = gtk::Label::new(Some(&ok));
    text.set_wrap(true);
    text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    text.set_justify(gtk::Justification::Center);
    let ok = gtk::Button::builder().child(&text).build();
    crate::a11y::label(&ok, &text.text());
    ok.set_widget_name("plugin-form-ok");
    ok.add_css_class("suggested-action");
    row.append(&cancel);
    row.append(&ok);
    footer.append(&row);
    Built {
        dialog,
        fields: form,
        cancel,
        ok,
    }
}

/// The buttons, and the end of the dialog without an answer.
fn connect(
    dialog: &adw::Dialog,
    form: &FieldForm,
    cancel: &gtk::Button,
    ok: &gtk::Button,
    sender: &async_channel::Sender<Option<FormReply>>,
) {
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let weak = dialog.downgrade();
    let held = form.clone();
    let answer = sender.clone();
    ok.connect_clicked(move |_| {
        let Some(dialog) = weak.upgrade() else {
            return;
        };
        match held.check() {
            Ok(values) => {
                let _ = answer.try_send(Some(FormReply { values }));
                dialog.close();
            }
            Err(field) => {
                if let Some(field) = field {
                    field.grab_focus();
                }
                announce(&dialog, &held);
            }
        }
    });
    let held = form.clone();
    let answer = sender.clone();
    dialog.connect_closed(move |_| {
        held.clear_passwords();
        // Keeps an answer that was given.
        let _ = answer.try_send(None);
    });
}

/// Shows the form of `question` over `window`, after those already there.
/// `None` when the user cancels or the form is not wanted any more.
pub(super) async fn show(
    question: &FormQuestion,
    window: &LcmdWindow,
    cancel: &CancelToken,
) -> Option<FormReply> {
    let turn = Turn::take(window);
    while !turn.has_come(window) {
        if !is_wanted(window, cancel) {
            return None;
        }
        glib::timeout_future(LOOK).await;
    }
    if !is_wanted(window, cancel) {
        return None;
    }

    let Built {
        dialog,
        fields: form,
        cancel: cancel_button,
        ok,
    } = build(question);

    let (sender, receiver) = async_channel::bounded::<Option<FormReply>>(1);
    connect(&dialog, &form, &cancel_button, &ok, &sender);
    set_dialog_default(&dialog, &ok);
    if let Some(field) = form.first_focus() {
        initial_focus(&dialog, &field);
    }
    dialog.present(Some(window));
    if !question.request.errors.is_empty() {
        // Once a screen reader has the dialog.
        let dialog = dialog.downgrade();
        let form = form.clone();
        glib::idle_add_local_once(move || {
            if let Some(dialog) = dialog.upgrade() {
                announce(&dialog, &form);
            }
        });
    }

    let watch = glib::timeout_add_local(LOOK, {
        let dialog = dialog.downgrade();
        let window = window.downgrade();
        let cancel = cancel.clone();
        let form = form.clone();
        move || {
            let wanted = window
                .upgrade()
                .is_some_and(|window| is_wanted(&window, &cancel));
            if !wanted {
                // A window that goes takes its dialogs without closing them.
                form.clear_passwords();
                let _ = sender.try_send(None);
                if let Some(dialog) = dialog.upgrade() {
                    dialog.force_close();
                }
            }
            glib::ControlFlow::Continue
        }
    });
    let reply = receiver.recv().await;
    watch.remove();
    drop(turn);
    reply.ok().flatten()
}

fn announce(dialog: &adw::Dialog, form: &FieldForm) {
    let errors = form.errors().join("\n");
    if !errors.is_empty() {
        crate::a11y::announce_with_priority(
            dialog.upcast_ref::<gtk::Widget>(),
            &errors,
            gtk::AccessibleAnnouncementPriority::High,
        );
    }
}
