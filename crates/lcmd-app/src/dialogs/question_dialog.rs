//! The question dialog: a short message with two to four answers.
//!
//! `adw::AlertDialog` stacks its answers vertically as soon as there are more
//! than two (its `prefer-wide-layout` is only a request, and the width cannot
//! be set) and is narrower than the form dialogs such as Copy (F5). Every confirmation and question of
//! lcmd therefore uses this dialog instead, built on `adw::Dialog` with the
//! same width rules as the forms: the heading and the message on top, optional
//! extra content, and the answers in one horizontal row at the bottom, the
//! first answer (Cancel) at the left and the default answer at the right. The
//! row wraps into further rows only when the dialog is squeezed (a
//! phone-sized window or a large text scale). The layout rules are in
//! docs/UI.md, "Window types and layout".
//!
//! The API follows `adw::AlertDialog` (`add_response`,
//! `set_response_appearance`, `set_default_response`, `set_close_response`,
//! `set_extra_child`, the `response` signal), so a question is built the same
//! way. Escape and closing the dialog give the close response.

use std::cell::{Cell, RefCell};

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use crate::dialogs::dialog_defaults::QUESTION_WIDTH;

/// The most buttons a question has; further answers go into a drop-down.
const MOST_BUTTONS: usize = 4;

mod imp {
    #[allow(clippy::wildcard_imports)]
    use super::*;
    use std::sync::OnceLock;

    #[derive(Default)]
    pub struct QuestionDialog {
        pub(super) heading: RefCell<Option<gtk::Label>>,
        pub(super) body: RefCell<Option<gtk::Label>>,
        pub(super) extra_slot: RefCell<Option<gtk::Box>>,
        pub(super) extra: RefCell<Option<gtk::Widget>>,
        pub(super) row: RefCell<Option<adw::WrapBox>>,
        pub(super) buttons: RefCell<Vec<(String, gtk::Button)>>,
        pub(super) default: RefCell<Option<String>>,
        pub(super) close_response: RefCell<Option<String>>,
        pub(super) responded: Cell<bool>,
        /// Escape was pressed in this main-loop turn: a close attempt is then
        /// the user's own answer, not the window being closed.
        pub(super) escape: Cell<bool>,
        /// Called when the dialog is closed by something else than Escape (the
        /// window is closed, a click outside): true if it took the question over.
        pub(super) elsewhere: RefCell<Option<std::rc::Rc<dyn Fn() -> bool>>>,
        /// The width the answers want in one row, with the margins.
        pub(super) wanted_width: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for QuestionDialog {
        const NAME: &'static str = "LcmdQuestionDialog";
        type Type = super::QuestionDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            // As `adw::AlertDialog`: assistive technology announces a question.
            klass.set_accessible_role(gtk::AccessibleRole::AlertDialog);
        }
    }

    impl ObjectImpl for QuestionDialog {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("response")
                        .param_types([String::static_type()])
                        .detailed()
                        .run_last()
                        .class_handler(|args| {
                            // Whoever emits it (button, Escape, a test), the
                            // question counts as answered.
                            if let Ok(dialog) = args[0].get::<super::QuestionDialog>() {
                                dialog.imp().responded.set(true);
                            }
                            None
                        })
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.obj().build();
        }
    }
    impl WidgetImpl for QuestionDialog {}
    impl AdwDialogImpl for QuestionDialog {}
}

/// A check box for the extra content of a question. A long label wraps, so the
/// dialog fits a narrow window.
pub(crate) fn wrapping_check(label: &str) -> gtk::CheckButton {
    let check = gtk::CheckButton::with_label(label);
    // `child()` does not give the label GTK makes itself.
    if let Some(label) = check.last_child().and_downcast::<gtk::Label>() {
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_xalign(0.0);
    }
    check.set_halign(gtk::Align::Start);
    check
}

glib::wrapper! {
    /// A question with a heading, a message and a row of answers.
    pub struct QuestionDialog(ObjectSubclass<imp::QuestionDialog>)
        @extends adw::Dialog, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

impl QuestionDialog {
    pub fn new(heading: Option<&str>, body: Option<&str>) -> Self {
        let dialog: Self = glib::Object::new();
        if let Some(heading) = heading {
            dialog.set_heading(heading);
        }
        if let Some(body) = body {
            dialog.set_body(body);
        }
        dialog
    }

    fn build(&self) {
        let imp = self.imp();
        self.set_content_width(QUESTION_WIDTH);
        // The minimum size of a dialog with breakpoints (a phone-sized window).
        self.set_width_request(320);
        self.set_height_request(1);
        // Escape and the close shortcut give the close response; `respond`
        // lifts the guard when the dialog really goes.
        self.set_can_close(false);

        // The message and the extra content scroll when the window is shorter
        // than they are (a phone-sized window, many answers); the answers
        // stay in view below them. Margins and spacing come from
        // `.dialog-content` (compact-aware).
        let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top.add_css_class("dialog-content");
        top.add_css_class("dialog-content-scrolled");

        let heading = gtk::Label::new(None);
        heading.add_css_class("title-2");
        heading.set_xalign(0.0);
        heading.set_wrap(true);
        heading.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        heading.set_selectable(false);
        heading.set_visible(false);
        top.append(&heading);

        // The message wraps (a name or path breaks anywhere) and is
        // selectable to copy a path out of it.
        let body = gtk::Label::new(None);
        body.set_xalign(0.0);
        body.set_wrap(true);
        body.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        body.set_selectable(true);
        // Not a Tab stop. `can-focus` rather than `focusable`: a selectable
        // label claims a focus it cannot take, and Tab then stops or loses the
        // focus at the message.
        body.set_can_focus(false);
        body.set_visible(false);
        top.append(&body);

        let extra = gtk::Box::new(gtk::Orientation::Vertical, 0);
        extra.set_visible(false);
        top.append(&extra);

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&top)
            .build();
        // Scrolls by wheel and touch; Tab goes to what is in it, not to it.
        scroller.set_focusable(false);
        // A wrapped message in a narrow window needs more than was asked for.
        crate::dialogs::dialog_defaults::grow_with_content(
            self.upcast_ref(),
            &scroller.vadjustment(),
        );

        // One row at the right; when the dialog is too narrow for it the
        // answers wrap to further rows. The size follows the content on its
        // own (an orientation switch by breakpoint changed the height after
        // the dialog had been sized, and a bottom sheet then cut off all but
        // the first answer).
        let row = adw::WrapBox::new();
        row.set_child_spacing(6);
        row.set_line_spacing(6);
        row.set_align(1.0);
        let footer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        footer.add_css_class("dialog-content-footer");
        footer.append(&row);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&scroller);
        content.append(&footer);

        self.set_child(Some(&content));

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    dialog.imp().escape.set(true);
                    let weak = dialog.downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(dialog) = weak.upgrade() {
                            dialog.imp().escape.set(false);
                        }
                    });
                }
                glib::Propagation::Proceed
            }
        ));
        self.add_controller(keys);
        self.connect_close_attempt(|dialog| {
            let hook = dialog.imp().elsewhere.borrow().clone();
            if !dialog.imp().escape.get()
                && !dialog.imp().responded.get()
                && let Some(hook) = hook
                && hook()
            {
                return;
            }
            let close = dialog.imp().close_response.borrow().clone();
            match close {
                Some(close) if !dialog.imp().responded.get() => dialog.respond(&close),
                _ => dialog.force_close(),
            }
        });

        imp.heading.replace(Some(heading));
        imp.body.replace(Some(body));
        imp.extra_slot.replace(Some(extra));
        imp.row.replace(Some(row));
    }

    pub fn heading(&self) -> Option<String> {
        let heading = self.imp().heading.borrow().as_ref()?.text();
        (!heading.is_empty()).then(|| heading.to_string())
    }

    pub fn set_heading(&self, heading: &str) {
        if let Some(label) = self.imp().heading.borrow().as_ref() {
            label.set_label(heading);
            label.set_visible(!heading.is_empty());
            if heading.is_empty() {
                self.reset_relation(gtk::AccessibleRelation::LabelledBy);
            } else {
                self.update_relation(&[gtk::accessible::Relation::LabelledBy(&[label
                    .upcast_ref::<gtk::Accessible>(
                )])]);
            }
        }
        self.set_title(heading);
    }

    pub fn body(&self) -> String {
        self.imp()
            .body
            .borrow()
            .as_ref()
            .map(|label| label.text().to_string())
            .unwrap_or_default()
    }

    pub fn set_body(&self, body: &str) {
        if let Some(label) = self.imp().body.borrow().as_ref() {
            label.set_label(body);
            label.set_visible(!body.is_empty());
            if body.is_empty() {
                self.reset_relation(gtk::AccessibleRelation::DescribedBy);
            } else {
                self.update_relation(&[gtk::accessible::Relation::DescribedBy(&[label
                    .upcast_ref::<gtk::Accessible>(
                )])]);
            }
        }
    }

    pub fn extra_child(&self) -> Option<gtk::Widget> {
        self.imp().extra.borrow().clone()
    }

    pub fn set_extra_child(&self, child: Option<&impl IsA<gtk::Widget>>) {
        let imp = self.imp();
        let Some(slot) = imp.extra_slot.borrow().clone() else {
            return;
        };
        if let Some(old) = imp.extra.take() {
            slot.remove(&old);
        }
        if let Some(child) = child {
            slot.append(child);
            imp.extra.replace(Some(child.clone().upcast()));
        }
        slot.set_visible(child.is_some());
        if let Some(content) = self.child() {
            crate::dialogs::dialog_defaults::activate_default_from_entries(&content);
        }
    }

    /// Adds an answer at the end of the row.
    pub fn add_response(&self, id: &str, label: &str) {
        self.add_button(id, &gtk::Button::with_label(label));
    }

    fn add_button(&self, id: &str, button: &gtk::Button) {
        let imp = self.imp();
        button.set_widget_name(id);
        let dialog = self.downgrade();
        // The name says what the button answers (see `choose_response`).
        button.connect_clicked(move |button| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.respond(&button.widget_name());
            }
        });
        if let Some(row) = imp.row.borrow().as_ref() {
            row.append(button);
            // The answers should fit one row: a dialog with many or long
            // answers is as wide as that row (plus the content margins); the
            // wrap box only wraps when the window cannot give that width.
            let (_, natural, _, _) = row.measure(gtk::Orientation::Horizontal, -1);
            imp.wanted_width.set(QUESTION_WIDTH.max(natural + 48));
            self.set_content_width(imp.wanted_width.get());
        }
        imp.buttons
            .borrow_mut()
            .push((id.to_owned(), button.clone()));
    }

    /// Adds one answer whose meaning is chosen elsewhere in the dialog, out of
    /// `choices` (response and label): the button gives the response of the
    /// current choice (the first one, until [`Self::choose_response`]) and is
    /// named after it. It is as wide and as high as its longest label needs,
    /// so nothing moves when the choice changes; in a narrow window that label
    /// wraps instead of the button going to a row of its own.
    pub fn add_chosen_response(&self, choices: &[(&str, String)]) {
        let Some((first, _)) = choices.first() else {
            return;
        };
        let labels = gtk::Stack::new();
        for (id, text) in choices {
            let label = gtk::Label::new(Some(text));
            label.set_wrap(true);
            label.set_justify(gtk::Justification::Center);
            labels.add_named(&label, Some(id));
        }
        if let Some(row) = self.imp().row.borrow().as_ref() {
            row.set_wrap_policy(adw::WrapPolicy::Minimum);
        }
        self.add_button(first, &gtk::Button::builder().child(&labels).build());
        self.choose_response(first);
    }

    /// The labels of the button of [`Self::add_chosen_response`], one page per
    /// choice, named after its response.
    pub fn chosen_labels(&self) -> Option<gtk::Stack> {
        self.imp()
            .buttons
            .borrow()
            .iter()
            .find_map(|(_, button)| button.child().and_downcast::<gtk::Stack>())
    }

    /// Makes `id`, one of the choices of [`Self::add_chosen_response`], what
    /// its button answers.
    pub fn choose_response(&self, id: &str) {
        let Some(labels) = self.chosen_labels() else {
            return;
        };
        let Some(label) = labels.child_by_name(id).and_downcast::<gtk::Label>() else {
            return;
        };
        for (name, button) in self.imp().buttons.borrow_mut().iter_mut() {
            if button.child().is_some_and(|child| child == labels) {
                id.clone_into(name);
                button.set_widget_name(id);
                labels.set_visible_child_name(id);
                button.update_property(&[gtk::accessible::Property::Label(&label.text())]);
            }
        }
    }

    /// Keeps the dialog narrower than a window `window_width` px wide can
    /// show it, so that the answers wrap at the width the dialog really has
    /// (the height is worked out from the width asked for; with more answers
    /// than fit in the window, the last row would otherwise not be counted
    /// and the content above the answers would be squeezed). Call before
    /// presenting the dialog.
    pub fn limit_width(&self, window_width: i32) {
        // `adw::Dialog` keeps a margin at each side of a floating dialog.
        let available = (window_width - 200).max(QUESTION_WIDTH);
        let wanted = self.imp().wanted_width.get().max(QUESTION_WIDTH);
        self.set_content_width(wanted.min(available));
    }

    pub fn add_responses(&self, responses: &[(&str, &str)]) {
        for (id, label) in responses {
            self.add_response(id, label);
        }
    }

    /// Adds the answers of a question whose number is not ours to decide (a
    /// server, a plugin, the system). Up to [`MOST_BUTTONS`] they are buttons,
    /// in the order given. With more, `refusal` (the safe answer) is one
    /// button and the others are choices of a drop-down appended to `content`
    /// (the caller makes it the extra child), with one button, named after the
    /// choice, that gives it. `appearance` applies to the answers that are
    /// not `refusal`.
    pub fn add_capped_responses(
        &self,
        responses: &[(String, String)],
        refusal: &str,
        appearance: adw::ResponseAppearance,
        content: &gtk::Box,
    ) {
        if responses.len() <= MOST_BUTTONS {
            for (id, label) in responses {
                self.add_response(id, label);
                if id != refusal {
                    self.set_response_appearance(id, appearance);
                }
            }
            return;
        }
        let (kept, others): (Vec<_>, Vec<_>) = responses.iter().partition(|(id, _)| id == refusal);
        for (id, label) in kept {
            self.add_response(id, label);
        }
        let others: Vec<(&str, String)> = others
            .into_iter()
            .map(|(id, label)| (id.as_str(), label.clone()))
            .collect();
        let names: Vec<&str> = others.iter().map(|(_, label)| label.as_str()).collect();
        let choice = gtk::DropDown::from_strings(&names);
        choice.set_widget_name("question-choice");
        crate::a11y::label(&choice, &crate::i18n::gettext("Answer"));
        content.append(&choice);
        self.add_chosen_response(&others);
        if let Some((first, _)) = others.first() {
            self.set_response_appearance(first, appearance);
        }
        let ids: Vec<String> = others.iter().map(|(id, _)| (*id).to_owned()).collect();
        let dialog = self.downgrade();
        choice.connect_selected_notify(move |choice| {
            if let Some(dialog) = dialog.upgrade()
                && let Some(id) = ids.get(choice.selected() as usize)
            {
                dialog.choose_response(id);
            }
        });
    }

    pub fn has_response(&self, id: &str) -> bool {
        self.button(id).is_some()
    }

    fn button(&self, id: &str) -> Option<gtk::Button> {
        self.imp()
            .buttons
            .borrow()
            .iter()
            .find(|(name, _)| name == id)
            .map(|(_, button)| button.clone())
    }

    pub fn set_response_appearance(&self, id: &str, appearance: adw::ResponseAppearance) {
        let Some(button) = self.button(id) else {
            return;
        };
        button.remove_css_class("suggested-action");
        button.remove_css_class("destructive-action");
        match appearance {
            adw::ResponseAppearance::Suggested => button.add_css_class("suggested-action"),
            adw::ResponseAppearance::Destructive => button.add_css_class("destructive-action"),
            _ => {}
        }
    }

    pub fn response_appearance(&self, id: &str) -> adw::ResponseAppearance {
        match self.button(id) {
            Some(button) if button.has_css_class("destructive-action") => {
                adw::ResponseAppearance::Destructive
            }
            Some(button) if button.has_css_class("suggested-action") => {
                adw::ResponseAppearance::Suggested
            }
            _ => adw::ResponseAppearance::Default,
        }
    }

    /// An answer that is not enabled cannot be chosen, not even with Enter.
    pub fn set_response_enabled(&self, id: &str, enabled: bool) {
        if let Some(button) = self.button(id) {
            button.set_sensitive(enabled);
        }
    }

    pub fn is_response_enabled(&self, id: &str) -> bool {
        self.button(id).is_some_and(|button| button.is_sensitive())
    }

    /// The answer Enter gives; it also takes the initial focus.
    pub fn set_default_response(&self, id: Option<&str>) {
        *self.imp().default.borrow_mut() = id.map(str::to_owned);
        let button = id.and_then(|id| self.button(id));
        self.set_default_widget(button.as_ref());
        if let Some(button) = button.filter(|_| !self.is_mapped()) {
            self.set_focus(Some(&button));
        }
    }

    pub fn default_response(&self) -> Option<String> {
        self.imp().default.borrow().clone()
    }

    /// The answer given when the dialog is closed with Escape.
    pub fn set_close_response(&self, id: &str) {
        *self.imp().close_response.borrow_mut() = Some(id.to_owned());
    }

    /// Connects to the `response` signal, for one answer when `detail` is set
    /// (as with `adw::AlertDialog`).
    pub fn connect_response<F: Fn(&Self, &str) + 'static>(
        &self,
        detail: Option<&str>,
        callback: F,
    ) -> glib::SignalHandlerId {
        let signal = detail.map_or_else(|| "response".to_owned(), |id| format!("response::{id}"));
        self.connect_closure(
            &signal,
            false,
            glib::closure_local!(move |dialog: &Self, response: &str| callback(dialog, response)),
        )
    }

    /// Sets what happens when the dialog is closed by something else than
    /// Escape (the window is closed, a click outside): `take_over` may move the
    /// question to another window and returns true when it did; the dialog is
    /// then closed without an answer.
    pub fn set_close_elsewhere(&self, take_over: impl Fn() -> bool + 'static) {
        *self.imp().elsewhere.borrow_mut() = Some(std::rc::Rc::new(take_over));
    }

    /// Gives `id` as the answer (once) and closes the dialog.
    pub fn respond(&self, id: &str) {
        if self.imp().responded.get() {
            self.force_close();
            return;
        }
        self.emit_by_name_with_details::<()>("response", glib::Quark::from_str(id), &[&id]);
        self.force_close();
    }
}
