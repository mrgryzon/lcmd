//! GUI tests of whom files copied in administrator mode are to belong to: the
//! question of a job and the choice in Preferences. The helper of these tests
//! runs with the user's own rights and can give nothing away, so the question
//! is shown as a job shows it (the jobs are tested in `lcmd-core`,
//! `helper/owner_tests.rs`). `LCMD_SHOT_DIR=DIR` also saves screenshots.
//! Each test is ignored and runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{AdminCopyOwner, Answer, JobQuestion, Location};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::elevation_mode_tests::Harness;
use crate::places::gui_tests::places_tests::screenshot;

fn ask(h: &Harness, id: lcmd_core::JobId, original_owner: Option<&str>) -> Receiver<Answer> {
    let answers = h.window.operations().test_ask(
        id,
        &JobQuestion::CopyOwner {
            folder: Location::local("/srv/www"),
            folder_owner: "alice".to_owned(),
            original_owner: original_owner.map(str::to_owned),
        },
    );
    h.wait("the question", &|| {
        h.window.operations().test_question().is_some()
    });
    Harness::pump(Duration::from_millis(400));
    answers
}

fn answer(h: &Harness, answers: &Receiver<Answer>) -> Answer {
    h.wait("the question to close", &|| {
        h.window.operations().test_question().is_none()
    });
    answers.recv_timeout(PATIENCE).unwrap()
}

/// The dialog looks as in the application (the harness has no style sheet).
fn style(h: &Harness) {
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::prelude::WidgetExt::display(&h.window),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn shoot(name: &str) {
    for (suffix, scheme) in [
        ("light", adw::ColorScheme::ForceLight),
        ("dark", adw::ColorScheme::ForceDark),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        screenshot(&format!("{name}-{suffix}"));
    }
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
}

fn combo_row(root: &gtk::Widget, title: &str) -> Option<adw::ComboRow> {
    if let Some(row) = root.downcast_ref::<adw::ComboRow>()
        && row.title() == title
    {
        return Some(row.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(row) = combo_row(&current, title) {
            return Some(row);
        }
        child = current.next_sibling();
    }
    None
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_owner_question_names_both_owners_and_is_answered_from_the_keyboard() {
    let h = Harness::new("copyowner-question");
    style(&h);

    // Cancel is what Enter does at first, and Escape always.
    let answers = ask(&h, 1, Some("the administrator (root)"));
    let question = h.window.operations().test_question().unwrap();
    assert_eq!(
        question.heading().as_deref(),
        Some("Who should own the copies?")
    );
    let body = question.body();
    assert!(
        body.starts_with(
            "The folder “www” belongs to alice. Items to be copied belong to the administrator (root)."
        ),
        "{body}"
    );
    for response in ["abort", "target_owner", "original_owner"] {
        assert!(question.has_response(response), "{response}");
    }
    assert!(!question.has_response("skip"), "nothing to skip");
    assert_eq!(question.default_response().as_deref(), Some("abort"));
    drop(question);
    shoot("owner-question");
    h.press(&["Escape"]);
    assert_eq!(answer(&h, &answers), Answer::Abort);

    let answers = ask(&h, 2, Some("bob"));
    h.press(&["Return"]);
    assert_eq!(answer(&h, &answers), Answer::Abort);

    let answers = ask(&h, 3, Some("bob"));
    h.press(&["Tab", "Return"]);
    assert_eq!(answer(&h, &answers), Answer::TargetOwner);

    // Owners that are not known are said to be so.
    let answers = ask(&h, 4, None);
    let body = h.window.operations().test_question().unwrap().body();
    assert!(body.contains("is not known"), "{body}");
    shoot("owner-question-unknown");
    crate::dialogs::gui_tests::question_tests::shoot_question(&h.window, "owner-keep");
    h.press(&["Tab", "Tab", "Return"]);
    assert_eq!(answer(&h, &answers), Answer::OriginalOwner);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_owner_setting_reaches_the_helper_that_is_running() {
    let h = Harness::new("copyowner-setting");
    style(&h);
    h.enter();
    let owner = || h.window.registry().elevation().unwrap().copy_owner();
    assert_eq!(owner(), AdminCopyOwner::Ask, "the default");

    let (close, root) = crate::settings::test_open_page(&h.window, "file-operations");
    Harness::pump(Duration::from_millis(600));
    let row = combo_row(&root, "Owner of files copied in administrator mode").expect("the row");
    let choices = row.model().and_downcast::<gtk::StringList>().unwrap();
    let choices: Vec<_> = (0..choices.n_items())
        .filter_map(|index| choices.string(index))
        .collect();
    assert_eq!(
        choices,
        ["Ask", "Owner of the target folder", "Original owner"]
    );
    assert_eq!(row.selected(), 0);
    row.grab_focus();
    Harness::pump(Duration::from_millis(400));
    shoot("owner-setting");

    for (selected, expected) in [
        (1, AdminCopyOwner::TargetFolder),
        (2, AdminCopyOwner::Original),
        (0, AdminCopyOwner::Ask),
    ] {
        row.set_selected(selected);
        h.wait("the running helper to follow", &|| owner() == expected);
        assert_eq!(
            h.window.config_snapshot().file_ops.admin_copy_owner,
            expected
        );
    }
    close();
}

/// "Always use this answer and don't ask again" sets the setting that
/// Preferences takes back; it counts only with an answer.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_owner_answer_can_be_kept() {
    let h = Harness::new("copyowner-keep");
    style(&h);
    let setting = || h.window.config_snapshot().file_ops.admin_copy_owner;
    let check = || {
        h.window
            .operations()
            .test_question()
            .unwrap()
            .extra_child()
            .and_downcast::<gtk::CheckButton>()
            .expect("the check")
    };
    let respond = |response: &str| {
        h.window
            .operations()
            .test_question()
            .unwrap()
            .respond(response);
    };

    let answers = ask(&h, 1, Some("bob"));
    assert!(!check().is_active(), "unticked at first");
    assert_eq!(
        check().label().as_deref(),
        Some("Always use this answer and don't ask again")
    );
    respond("target_owner");
    assert_eq!(answer(&h, &answers), Answer::TargetOwner);
    assert_eq!(setting(), AdminCopyOwner::Ask, "not ticked");

    let answers = ask(&h, 2, Some("bob"));
    check().set_active(true);
    h.press(&["Escape"]);
    assert_eq!(answer(&h, &answers), Answer::Abort);
    assert_eq!(setting(), AdminCopyOwner::Ask, "cancelled");

    for (id, response, expected, kept) in [
        (
            3,
            "target_owner",
            Answer::TargetOwner,
            AdminCopyOwner::TargetFolder,
        ),
        (
            4,
            "original_owner",
            Answer::OriginalOwner,
            AdminCopyOwner::Original,
        ),
    ] {
        let answers = ask(&h, id, Some("bob"));
        check().set_active(true);
        respond(response);
        assert_eq!(answer(&h, &answers), expected);
        assert_eq!(setting(), kept);
        // Taken back, as Preferences does: the question offers it again.
        h.window
            .save_config_setting("file_ops.admin_copy_owner", &"ask")
            .unwrap();
        assert_eq!(setting(), AdminCopyOwner::Ask);
    }

    // The running helper follows the kept answer.
    h.enter();
    let answers = ask(&h, 5, Some("bob"));
    check().set_active(true);
    respond("original_owner");
    assert_eq!(answer(&h, &answers), Answer::OriginalOwner);
    h.wait("the running helper to follow", &|| {
        h.window.registry().elevation().unwrap().copy_owner() == AdminCopyOwner::Original
    });
}

/// The question with its check, audited.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_the_owner_question() {
    let h = Harness::new("copyowner-a11y");
    let _answers = ask(&h, 1, Some("bob"));
    let question = h.window.operations().test_question().unwrap();
    crate::dialogs::gui_tests::question_tests::assert_accessible(question.upcast_ref());
}
