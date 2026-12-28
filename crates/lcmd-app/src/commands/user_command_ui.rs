//! The dialogs of user commands that run a program: the questions asked
//! before it runs ("{ask:…}" values, "confirm first") and the window with its
//! output.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::script::user::Answer;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::dialog_defaults::{
    FORM_WIDTH, LARGE_WIDTH, button_row, caption, form, initial_focus, set_dialog_default,
};
use crate::dialogs::question_dialog::{QuestionDialog, wrapping_check};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// Asks for the values of the `{ask:…}` placeholders, one entry per prompt.
/// `done` gets the answers (prompt text to typed value) when the user runs
/// the command; Cancel and Escape drop it.
pub(super) fn ask_values(
    window: &LcmdWindow,
    title: &str,
    prompts: &[String],
    done: impl FnOnce(BTreeMap<String, String>) + 'static,
) {
    let (dialog, content) = form(title, None, FORM_WIDTH);
    content.set_widget_name("user-command-ask");
    let mut entries = Vec::new();
    for (index, prompt) in prompts.iter().enumerate() {
        let entry = gtk::Entry::new();
        entry.set_widget_name(&format!("user-command-ask-{index}"));
        entry.set_tooltip_text(Some(prompt));
        content.append(&caption(prompt, &entry));
        crate::a11y::label(&entry, prompt);
        content.append(&entry);
        entries.push((prompt.clone(), entry));
    }
    let row = button_row();
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let run = gtk::Button::with_label(&gettext("Run"));
    run.add_css_class("suggested-action");
    run.set_widget_name("user-command-ask-run");
    row.append(&cancel);
    row.append(&run);
    content.append(&row);
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let done = Rc::new(RefCell::new(Some(done)));
    let weak = dialog.downgrade();
    run.connect_clicked(move |_| {
        let answers = entries
            .iter()
            .map(|(prompt, entry)| (prompt.clone(), entry.text().to_string()))
            .collect();
        if let Some(done) = done.borrow_mut().take() {
            done(answers);
        }
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    set_dialog_default(&dialog, &run);
    dialog.present(Some(window));
}

/// "Run …?": a question showing the command line; `done` runs on "Run".
pub(super) fn confirm(window: &LcmdWindow, title: &str, line: &str, done: impl FnOnce() + 'static) {
    let dialog = QuestionDialog::new(
        // Translators: {title} is the name of a user command.
        Some(&gettext("Run {title}?").fill(&[("title", &title)])),
        Some(line),
    );
    dialog.add_responses(&[("cancel", &gettext("Cancel")), ("run", &gettext("Run"))]);
    dialog.set_response_appearance("run", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("run"));
    dialog.set_close_response("cancel");
    let done = RefCell::new(Some(done));
    dialog.connect_response(None, move |_, response| {
        if response == "run"
            && let Some(done) = done.borrow_mut().take()
        {
            done();
        }
    });
    dialog.present(Some(window));
}

/// What a program that ran with "show output" left.
pub(super) struct Finished {
    pub title: String,
    pub line: String,
    pub text: String,
    pub truncated: bool,
    /// "Exit code 0" or why it failed.
    pub status: String,
    pub ok: bool,
}

/// The output window: the status, the text (selectable, copyable) and a
/// note when it was cut.
pub(super) fn show_output(window: &LcmdWindow, finished: &Finished) {
    let (dialog, content) = form(&finished.title, None, LARGE_WIDTH);
    content.set_widget_name("user-command-output");
    let line = gtk::Label::new(Some(&finished.line));
    line.set_xalign(0.0);
    line.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    line.set_tooltip_text(Some(&finished.line));
    line.add_css_class("dim-label");
    line.add_css_class("monospace");
    content.append(&line);
    let status = gtk::Label::new(Some(&finished.status));
    status.set_widget_name("user-command-output-status");
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.add_css_class(if finished.ok { "success" } else { "error" });
    content.append(&status);

    let text = gtk::TextView::new();
    text.set_widget_name("user-command-output-text");
    text.set_editable(false);
    text.set_cursor_visible(true);
    text.set_monospace(true);
    text.set_wrap_mode(gtk::WrapMode::WordChar);
    text.set_left_margin(6);
    text.set_right_margin(6);
    text.buffer().set_text(&if finished.text.is_empty() {
        gettext("(no output)")
    } else {
        finished.text.clone()
    });
    crate::a11y::label(&text, &gettext("Output of the command"));
    let scroller = gtk::ScrolledWindow::builder()
        .min_content_height(240)
        .max_content_height(480)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&text)
        .build();
    scroller.add_css_class("card");
    content.append(&scroller);
    if finished.truncated {
        let note = gtk::Label::new(Some(&gettext("Output truncated")));
        note.set_xalign(0.0);
        note.add_css_class("dim-label");
        content.append(&note);
    }

    let row = button_row();
    let copy = gtk::Button::with_label(&gettext("Copy output"));
    copy.set_widget_name("user-command-output-copy");
    let close = gtk::Button::with_label(&gettext("Close"));
    row.append(&copy);
    row.append(&close);
    content.append(&row);
    let output = finished.text.clone();
    copy.connect_clicked(move |button| {
        button.clipboard().set_text(&output);
    });
    let weak = dialog.downgrade();
    close.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    set_dialog_default(&dialog, &close);
    dialog.present(Some(window));
}

/// `done` once: with the answer, or with `None` when the dialog closes
/// without one.
type Once<T> = Rc<RefCell<Option<Box<dyn FnOnce(Option<T>)>>>>;

fn once<T: 'static>(done: impl FnOnce(Option<T>) + 'static) -> Once<T> {
    Rc::new(RefCell::new(Some(Box::new(done))))
}

fn answer<T>(done: &Once<T>, value: Option<T>) {
    if let Some(done) = done.borrow_mut().take() {
        done(value);
    }
}

/// A form with `prompt`, the field `field` and Cancel and Continue; `value`
/// reads the answer when Continue is pressed.
fn ask_form<T: 'static>(
    window: &LcmdWindow,
    title: &str,
    prompt: &str,
    name: &str,
    field: &gtk::Widget,
    value: impl Fn() -> T + 'static,
    done: impl FnOnce(Option<T>) + 'static,
) {
    let (dialog, content) = form(title, None, FORM_WIDTH);
    content.set_widget_name(name);
    content.append(&caption(prompt, field));
    crate::a11y::label(field, prompt);
    content.append(field);
    let row = button_row();
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    // Translators: button of a question a user script asks: hands the
    // answer to the script, which goes on.
    let ok = gtk::Button::with_label(&gettext("Continue"));
    ok.add_css_class("suggested-action");
    ok.set_widget_name(&format!("{name}-ok"));
    row.append(&cancel);
    row.append(&ok);
    content.append(&row);
    let done = once(done);
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let weak = dialog.downgrade();
    let on_ok = done.clone();
    ok.connect_clicked(move |_| {
        answer(&on_ok, Some(value()));
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    dialog.connect_closed(move |_| answer(&done, None));
    set_dialog_default(&dialog, &ok);
    initial_focus(&dialog, field);
    dialog.present(Some(window));
}

/// A text a script asks for (`ask`).
pub(super) fn ask_text(
    window: &LcmdWindow,
    title: &str,
    prompt: &str,
    default: &str,
    done: impl FnOnce(Option<String>) + 'static,
) {
    let entry = gtk::Entry::new();
    entry.set_widget_name("user-script-ask-text");
    entry.set_text(default);
    entry.set_activates_default(true);
    let field = entry.clone();
    ask_form(
        window,
        title,
        prompt,
        "user-script-ask",
        entry.upcast_ref(),
        move || field.text().to_string(),
        done,
    );
}

/// One of `options` a script asks for (`choose`); the answer is its index.
pub(super) fn choose(
    window: &LcmdWindow,
    title: &str,
    prompt: &str,
    options: &[String],
    done: impl FnOnce(Option<usize>) + 'static,
) {
    let strings: Vec<&str> = options.iter().map(String::as_str).collect();
    let list = gtk::DropDown::from_strings(&strings);
    list.set_widget_name("user-script-choose-list");
    list.set_enable_search(options.len() > 10);
    let field = list.clone();
    ask_form(
        window,
        title,
        prompt,
        "user-script-choose",
        list.upcast_ref(),
        move || field.selected() as usize,
        done,
    );
}

/// A yes or no question of a script (`confirm`): `true` for Yes.
pub(super) fn yes_no(window: &LcmdWindow, question: &str, done: impl FnOnce(bool) + 'static) {
    let dialog = QuestionDialog::new(Some(question), None);
    dialog.add_responses(&[("no", &gettext("No")), ("yes", &gettext("Yes"))]);
    dialog.set_response_appearance("yes", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("yes"));
    dialog.set_close_response("no");
    let done = RefCell::new(Some(done));
    dialog.connect_response(None, move |_, response| {
        if let Some(done) = done.borrow_mut().take() {
            done(response == "yes");
        }
    });
    dialog.present(Some(window));
}

/// "Run …?" before a program a script starts. `done` gets [`Answer::Yes`] for
/// Run, [`Answer::YesForRun`] for Run with the check set, else [`Answer::No`].
/// The check is off each time and counts with Run only.
pub(super) fn confirm_program(
    window: &LcmdWindow,
    title: &str,
    line: &str,
    done: impl FnOnce(Answer) + 'static,
) {
    let dialog = QuestionDialog::new(
        // Translators: {title} is the name of a user command whose script starts a program.
        Some(&gettext("Let {title} run this program?").fill(&[("title", &title)])),
        Some(line),
    );
    dialog.add_responses(&[("cancel", &gettext("Cancel")), ("run", &gettext("Run"))]);
    dialog.set_response_appearance("run", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("run"));
    dialog.set_close_response("cancel");
    // Translators: check box of the question before a script starts a program.
    // "This run" is the one time the script is running now.
    let check = wrapping_check(&gettext("Also the other programs of this run"));
    check.set_widget_name("user-script-run-all");
    let note = gtk::Label::new(Some(&gettext(
        "The later commands are not shown before they run.",
    )));
    note.set_widget_name("user-script-run-all-note");
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    note.add_css_class("dim-label");
    check.update_relation(&[gtk::accessible::Relation::DescribedBy(&[note.upcast_ref()])]);
    let extra = gtk::Box::new(gtk::Orientation::Vertical, 6);
    extra.append(&check);
    extra.append(&note);
    dialog.set_extra_child(Some(&extra));
    let done = RefCell::new(Some(done));
    dialog.connect_response(None, move |_, response| {
        if let Some(done) = done.borrow_mut().take() {
            done(match response {
                "run" if check.is_active() => Answer::YesForRun,
                "run" => Answer::Yes,
                _ => Answer::No,
            });
        }
    });
    dialog.present(Some(window));
}
