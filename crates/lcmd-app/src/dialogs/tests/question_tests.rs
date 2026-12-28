//! GUI test of a question whose answers are not lcmd's to count (a server, a
//! plugin, the system): at most four buttons, further answers in a drop-down.
//! Ignored: it must run in its own process on an isolated X11 display.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::places::gui_tests::places_tests::screenshot;

fn responses(count: usize) -> Vec<(String, String)> {
    let mut responses = vec![("cancel".to_owned(), "Cancel".to_owned())];
    responses.extend((1..count).map(|i| (format!("choice-{i}"), format!("Answer number {i}"))));
    responses
}

fn buttons(dialog: &QuestionDialog) -> Vec<gtk::Button> {
    crate::operations::descendants(&dialog.child().expect("content"))
        .into_iter()
        // The drop-down has a button of its own.
        .filter(|widget| widget.ancestor(gtk::DropDown::static_type()).is_none())
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .collect()
}

#[test]
#[ignore = "GTK can be initialised only once per process"]
fn a_question_with_many_answers_offers_them_in_a_drop_down() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let window = adw::Window::new();
    window.set_default_size(900, 600);
    window.present();

    for count in [3, 4] {
        let dialog = QuestionDialog::new(Some("Question"), None);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        dialog.add_capped_responses(
            &responses(count),
            "cancel",
            adw::ResponseAppearance::Destructive,
            &content,
        );
        assert!(content.first_child().is_none(), "{count} are buttons");
        assert_eq!(buttons(&dialog).len(), count);
    }

    let dialog = QuestionDialog::new(Some("Question"), None);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    dialog.add_capped_responses(
        &responses(8),
        "cancel",
        adw::ResponseAppearance::Destructive,
        &content,
    );
    dialog.set_extra_child(Some(&content));
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let answers = Rc::new(RefCell::new(Vec::new()));
    let got = answers.clone();
    dialog.connect_response(None, move |_, response| {
        got.borrow_mut().push(response.to_owned());
    });
    dialog.present(Some(&window));
    assert_eq!(buttons(&dialog).len(), 2);
    let choice = content
        .first_child()
        .and_downcast::<gtk::DropDown>()
        .expect("a drop-down");
    assert_eq!(choice.model().unwrap().n_items(), 7);
    assert!(dialog.has_response("choice-1"));
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    screenshot("question-many-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot("question-many-dark");
    choice.set_selected(4);
    assert!(dialog.has_response("choice-5"));
    assert_eq!(
        dialog.response_appearance("choice-5"),
        adw::ResponseAppearance::Destructive
    );
    dialog.respond("choice-5");
    assert_eq!(*answers.borrow(), ["choice-5"]);
}

/// Screenshots of the visible question of `window` (with `LCMD_SHOT_DIR`):
/// light and dark, at the window's size and 360 px wide.
pub(crate) fn shoot_question(window: &impl IsA<gtk::Window>, name: &str) {
    if std::env::var_os("LCMD_SHOT_DIR").is_none() {
        return;
    }
    let settle = || {
        let context = glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(700);
        while std::time::Instant::now() < until {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let window = window.upcast_ref::<gtk::Window>();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::prelude::WidgetExt::display(window),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let (width, height) = window.default_size();
    // The opening animation has to end first: libadwaita loses the sheet of a
    // dialog that becomes a bottom sheet while it still opens.
    settle();
    for (suffix, size) in [("", (width, height)), ("-360", (360, 640))] {
        window.set_default_size(size.0, size.1);
        for (mode, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            settle();
            screenshot(&format!("{name}{suffix}-{mode}"));
        }
    }
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    window.set_default_size(width, height);
    settle();
    gtk::style_context_remove_provider_for_display(
        &gtk::prelude::WidgetExt::display(window),
        &provider,
    );
}

/// The accessibility audit of one question: names, roles, keyboard access.
pub(crate) fn assert_accessible(dialog: &adw::Dialog) {
    let root = dialog.upcast_ref::<gtk::Widget>();
    let mut findings = crate::a11y::a11y_audit::audit_tree(root);
    findings.extend(crate::a11y::a11y_audit::audit_keyboard_access(root));
    findings.extend(crate::a11y::a11y_audit::audit_question_dialog(dialog));
    findings.extend(crate::a11y::a11y_audit::audit_dialog_title(dialog));
    assert!(findings.is_empty(), "{findings:#?}");
}
