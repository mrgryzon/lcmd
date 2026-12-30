//! GUI test of the window-type guideline (docs/UI.md, "Window types and
//! layout"): a question is never narrower than a form dialog and lays its
//! answers out in one horizontal row.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while !done() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

fn buttons(root: &gtk::Widget, found: &mut Vec<gtk::Button>) {
    if let Some(button) = root.downcast_ref::<gtk::Button>() {
        found.push(button.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        buttons(&current, found);
        child = current.next_sibling();
    }
}

/// The bounds of `widget` in the coordinates of `root`.
fn bounds(widget: &gtk::Widget, root: &gtk::Widget) -> gtk::graphene::Rect {
    widget.compute_bounds(root).expect("widget bounds")
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::sized(id, 1100, 700)
    }

    fn sized(id: &str, width: i32, height: i32) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let application = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let root: PathBuf = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let (left, right) = (root.join("left"), root.join("right"));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), "new").unwrap();
        std::fs::write(left.join("b.txt"), "b").unwrap();
        std::fs::write(right.join("a.txt"), "old").unwrap();
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(width, height);
        window.present();
        let harness = Self { window, root };
        assert!(pump(PATIENCE_SECS, &|| {
            let state = harness.window.state_snapshot();
            let tab = state.panel(Side::Left).active_tab();
            matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
                && tab.listing.entries.iter().any(|e| e.name == "a.txt")
        }));
        harness.select("a.txt");
        harness
    }

    fn select(&self, name: &str) {
        let selection = self.window.panel(Side::Left).selection();
        let index = (0..selection.n_items())
            .find(|index| {
                selection
                    .item(*index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|object| object.name() == name)
            })
            .expect("file listed");
        selection.set_selected(index);
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    /// Saves the window in `LCMD_SHOT_DIR` (when set) as `NAME-{light,dark}.png`.
    fn shot(&self, name: &str) {
        let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
            return;
        };
        for (scheme, suffix) in [
            (adw::ColorScheme::ForceLight, "light"),
            (adw::ColorScheme::ForceDark, "dark"),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            pump(1, &|| false);
            let texture = crate::devtools::window_texture(&self.window).expect("window texture");
            texture
                .save_to_png(std::path::Path::new(&dir).join(format!("{name}-{suffix}.png")))
                .expect("PNG");
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn conflict_question_is_as_wide_as_the_copy_form_and_its_answers_form_a_row() {
    let h = Harness::new("dialoglayout");
    let ops = h.window.operations();
    h.activate("copy");
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_form()
        .is_some_and(|form| form.is_mapped())));
    let form = ops.test_form().unwrap();
    assert!(pump(PATIENCE_SECS, &|| form
        .child()
        .is_some_and(|c| c.width() > 0)));
    let form_width = form.child().unwrap().width();
    h.shot("shot-copy-form");
    ops.test_submit_copy();

    assert!(pump(PATIENCE_SECS, &|| ops
        .test_question()
        .is_some_and(|q| q.is_mapped())));
    let question = ops.test_question().unwrap();
    assert!(pump(PATIENCE_SECS, &|| question
        .child()
        .is_some_and(|c| c.width() > 0)));
    let content = question.child().unwrap();
    assert!(
        content.width() >= form_width,
        "question {} px wide, copy form {form_width} px",
        content.width()
    );
    h.shot("shot-conflict-question");

    assert_one_row_of_three(&h.window, &question);
    question.emit_by_name::<()>("response", &[&"abort"]);
    question.close();
}

/// Abort, Skip and the chosen action: one row, left to right, inside the
/// dialog and the window, whatever is chosen, and nothing moves with the
/// choice.
fn assert_one_row_of_three(
    window: &LcmdWindow,
    question: &crate::dialogs::question_dialog::QuestionDialog,
) {
    // The dialog grows into place as it opens.
    pump(1, &|| false);
    let content = question.child().unwrap();
    let mut found = Vec::new();
    buttons(&content, &mut found);
    let found: Vec<_> = found
        .into_iter()
        .filter(|button| button.parent().is_some_and(|p| p.is::<adw::WrapBox>()))
        .collect();
    assert_eq!(found.len(), 3);
    let window: gtk::Widget = window.clone().upcast();
    let places = || -> Vec<_> {
        found
            .iter()
            .map(|button| bounds(button.upcast_ref(), &window))
            .collect()
    };
    let first = places();
    for rect in &first {
        assert!(
            rect.x() >= 0.0
                && rect.y() >= 0.0
                && rect.x() + rect.width()
                    <= f32::from(u16::try_from(window.width()).unwrap_or(u16::MAX))
                && rect.y() + rect.height()
                    <= f32::from(u16::try_from(window.height()).unwrap_or(u16::MAX)),
            "an answer lies at {rect:?} outside the window {}x{}",
            window.width(),
            window.height()
        );
    }
    for pair in first.windows(2) {
        assert!(
            pair[1].x() >= pair[0].x() + pair[0].width()
                && (pair[0].y() + pair[0].height() / 2.0 - pair[1].y() - pair[1].height() / 2.0)
                    .abs()
                    < 1.0,
            "one row, left to right: {first:?}"
        );
    }
    for response in crate::operations::conflict_choice::choices_of(question) {
        crate::operations::conflict_choice::choose(question, &response);
        pump(1, &|| false);
        assert_eq!(places(), first, "{response} moves the answers");
    }
}

/// With `LCMD_SHOT_DIR` set, saves the delete confirmation and the error
/// question in both colour schemes; compare them with the copy form and the
/// conflict question of the test above.
// Unix only: the error comes from a folder with mode 0o555.
#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn question_screenshots() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new("dialogshots");
    let ops = h.window.operations();
    h.activate("delete");
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_alert()
        .is_some_and(|a| a.is_mapped())));
    pump(1, &|| false);
    h.shot("shot-delete-question");
    let alert = ops.test_alert().unwrap();
    alert.emit_by_name::<()>("response", &[&"cancel"]);
    alert.close();

    // An error: removing a name from a read-only folder fails.
    let left = h.root.join("left");
    std::fs::set_permissions(&left, std::fs::Permissions::from_mode(0o555)).unwrap();
    h.select("b.txt");
    h.activate("delete");
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_alert()
        .is_some_and(|a| a.is_mapped())));
    ops.test_confirm_delete();
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_question()
        .is_some_and(|q| q.is_mapped())));
    pump(1, &|| false);
    h.shot("shot-error-question");
    let question = ops.test_question().unwrap();
    question.emit_by_name::<()>("response", &[&"abort"]);
    question.close();
    std::fs::set_permissions(&left, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The first widget below `root` that matches `wanted`.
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

/// Preferences must be able to shrink with its window: the rows of the launch
/// rules once needed 800 px, which made the page wider than a dialog in a
/// window of 1000 px (a 1280 px screen at 125 %) and cut off the controls on
/// its right.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn preferences_page_does_not_demand_more_than_a_narrow_window_gives() {
    let h = Harness::sized("prefsnarrow", 900, 700);
    h.activate("preferences");
    let window: gtk::Widget = h.window.clone().upcast();
    assert!(pump(PATIENCE_SECS, &|| find(&window, &|widget| widget
        .has_css_class("preferences-content"))
    .is_some_and(|content| content.is_mapped())));
    let content = find(&window, &|widget| {
        widget.has_css_class("preferences-content")
    })
    .unwrap();
    let (minimum, _, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
    assert!(
        minimum <= 640,
        "the settings page needs at least {minimum} px of width"
    );
}

/// The options of "Find duplicates" scroll in a window shorter than the form
/// (1280x800 at 150 % leaves about 500 px) and its buttons stay visible.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn find_duplicates_buttons_stay_in_a_short_window() {
    let h = Harness::sized("dupshort", 900, 420);
    h.activate("find-duplicates");
    let window: gtk::Widget = h.window.clone().upcast();
    let start = |root: &gtk::Widget| {
        find(root, &|widget| {
            widget.widget_name() == "duplicates-dialog-start"
        })
    };
    assert!(pump(PATIENCE_SECS, &|| start(&window)
        .is_some_and(|b| b.is_mapped())));
    pump(1, &|| false);
    let button = start(&window).unwrap();
    let rect = bounds(&button, &window);
    assert!(
        rect.y() + rect.height() <= f32::from(u16::try_from(window.height()).unwrap_or(u16::MAX)),
        "the Find button ends at {} in a window {} px high",
        rect.y() + rect.height(),
        window.height()
    );
}

/// A question in a narrow window (its answers go below each other) is as high
/// as its content: every answer lies inside the dialog and the window.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn delete_question_in_a_narrow_window_shows_all_answers() {
    let h = Harness::sized("deletenarrow", 400, 700);
    let ops = h.window.operations();
    h.activate("delete");
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_alert()
        .is_some_and(|a| a.is_mapped())));
    pump(1, &|| false);
    let alert = ops.test_alert().unwrap();
    let content = alert.child().unwrap();
    let mut found = Vec::new();
    buttons(&content, &mut found);
    let found: Vec<_> = found
        .into_iter()
        .filter(|button| button.is_visible() && button.label().is_some())
        .collect();
    assert!(found.len() >= 3, "{} answers", found.len());
    let window: gtk::Widget = h.window.clone().upcast();
    for button in &found {
        let rect = bounds(button.upcast_ref(), &content);
        assert!(
            rect.y() >= 0.0
                && rect.y() + rect.height()
                    <= f32::from(u16::try_from(content.height()).unwrap_or(u16::MAX)) + 0.5,
            "{:?} lies at {rect:?} in a dialog {} px high",
            button.label(),
            content.height()
        );
        let in_window = bounds(button.upcast_ref(), &window);
        assert!(
            in_window.y() + in_window.height()
                <= f32::from(u16::try_from(window.height()).unwrap_or(u16::MAX)),
            "{:?} lies at {in_window:?} outside the window {}x{} (dialog {}x{})",
            button.label(),
            window.width(),
            window.height(),
            content.width(),
            content.height()
        );
    }
    alert.emit_by_name::<()>("response", &[&"cancel"]);
    alert.close();
}

/// The "already exists" question with every action (also Resume) in the
/// smallest window (360x294) and in a small one (853x533): three answers on
/// one row, inside the window. With `LCMD_SHOT_DIR` set it saves the window in
/// both colour schemes.
fn conflict_question_in_a_small_window(id: &str, width: i32, height: i32) {
    let h = Harness::sized(id, width, height);
    // A partial copy at the destination, so that Resume is offered too.
    std::fs::write(h.root.join("right/a.txt"), "ne").unwrap();
    let ops = h.window.operations();
    h.activate("copy");
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_form()
        .is_some_and(|form| form.is_mapped())));
    pump(1, &|| false);
    ops.test_submit_copy();
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_question()
        .is_some_and(|q| q.is_mapped())));
    pump(1, &|| false);
    let question = ops.test_question().unwrap();
    assert!(
        question.has_response("resume"),
        "the worst case, preselected"
    );
    h.shot(&format!("shot-{id}"));
    assert_one_row_of_three(&h.window, &question);
    question.emit_by_name::<()>("response", &[&"abort"]);
    question.close();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn conflict_question_fits_the_minimum_window() {
    conflict_question_in_a_small_window("conflictmin", 360, 294);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn conflict_question_fits_a_small_window() {
    conflict_question_in_a_small_window("conflictsmall", 853, 533);
}

/// One form of the guard test below: the file the panel cursor is on, the
/// command that opens the form and the name of its screenshots.
struct FormCase {
    name: &'static str,
    cursor: &'static str,
    action: &'static str,
}

const fn form(name: &'static str, cursor: &'static str, action: &'static str) -> FormCase {
    FormCase {
        name,
        cursor,
        action,
    }
}

fn for_each(root: &gtk::Widget, visit: &mut dyn FnMut(&gtk::Widget)) {
    visit(root);
    let mut child = root.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        for_each(&current, visit);
    }
}

/// Every form that can be opened in a test. A new form gets a row here.
const FORMS: &[FormCase] = &[
    form("copy", "a.txt", "copy"),
    form("move", "a.txt", "move"),
    form("copy-here", "a.txt", "copy-here"),
    form("link", "a.txt", "link"),
    form("new-file", "a.txt", "new-file"),
    form("new-folder", "a.txt", "mkdir"),
    form("rename", "a.txt", "rename"),
    form("pack", "a.txt", "pack"),
    form("unpack", "c.zip", "unpack"),
    form("split", "b.txt", "split"),
    form("combine", "part.001", "combine"),
    form("encode", "a.txt", "encode"),
    form("decode", "a.txt", "decode"),
    form("checksum-create", "a.txt", "checksum-create"),
    form("checksum-results", "sums.sha256", "checksum-verify"),
    form("find-duplicates", "a.txt", "find-duplicates"),
    form("disk-usage", "a.txt", "disk-usage"),
    form("select", "a.txt", "mark-mask"),
    form("unselect", "a.txt", "unmark-mask"),
    form("filter", "a.txt", "filter"),
    form("connect-server", "a.txt", "connect-server"),
    form("save-file-list", "a.txt", "save-file-list"),
    form("edit-comment", "a.txt", "edit-comment"),
    form("properties", "a.txt", "context-properties"),
];

/// Opens every form of [`FORMS`] in a window `width` px wide and returns what
/// is wrong with them.
fn check_forms(h: &Harness, width: i32, suffix: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for case in FORMS {
        h.select(case.cursor);
        h.activate(case.action);
        let dialog = || adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window);
        if !pump(PATIENCE_SECS, &|| dialog().is_some_and(|d| d.is_mapped())) {
            problems.push(format!("{}: did not open", case.name));
            continue;
        }
        pump(1, &|| false);
        let form = dialog().unwrap();
        let content = form.child().expect("form content");
        let minimum = content.measure(gtk::Orientation::Horizontal, -1).0;
        if minimum > width || content.width() > width {
            problems.push(format!(
                "{}: needs {minimum} px and is {} px wide",
                case.name,
                content.width()
            ));
        }
        // Nothing is cut off. (Opening "More conditions" first:
        // what it holds has to fit too.)
        for_each(&content, &mut |widget| {
            if let Some(expander) = widget.downcast_ref::<gtk::Expander>() {
                expander.set_expanded(true);
            }
        });
        pump(1, &|| false);
        let window: gtk::Widget = h.window.clone().upcast();
        let mut outside = None;
        let right = f32::from(u16::try_from(window.width()).unwrap_or(u16::MAX)) + 0.5;
        let bottom = f32::from(u16::try_from(window.height()).unwrap_or(u16::MAX)) + 0.5;
        for_each(&content, &mut |widget| {
            if widget.is_mapped()
                && (widget.is::<gtk::Button>() || widget.is::<gtk::Entry>())
                && let Some(rect) = widget.compute_bounds(&window)
                && (rect.x() < 0.0
                    || rect.x() + rect.width() > right
                    // Below the window, unless it can be scrolled into view.
                    || (rect.y() + rect.height() > bottom
                        && widget.ancestor(gtk::ScrolledWindow::static_type()).is_none()))
            {
                outside = Some(format!("{} at {rect:?}", widget.type_().name()));
            }
        });
        if let Some(outside) = outside {
            problems.push(format!("{}: cut off: {outside}", case.name));
        }
        // What opened later gets the room the window has, not a slit to
        // scroll it in.
        for_each(&content, &mut |widget| {
            if let Some(scroller) = widget.downcast_ref::<gtk::ScrolledWindow>()
                && widget.is_mapped()
                && widget
                    .first_child()
                    .and_then(|viewport| viewport.first_child())
                    .is_some_and(|child| child.has_css_class("dialog-content-scrolled"))
            {
                let adjustment = scroller.vadjustment();
                if adjustment.upper() > adjustment.page_size()
                    && content.height() < window.height() - 100
                {
                    problems.push(format!(
                        "{}: scrolls in a dialog of {} px in a window of {} px",
                        case.name,
                        content.height(),
                        window.height()
                    ));
                }
            }
        });
        let focus = gtk::prelude::GtkWindowExt::focus(&h.window);
        match &focus {
            // The button inside a drop-down is the drop-down.
            Some(focus)
                if focus.is::<gtk::Button>()
                    && focus.ancestor(gtk::DropDown::static_type()).is_none() =>
            {
                let button = focus.downcast_ref::<gtk::Button>().unwrap();
                problems.push(format!(
                    "{}: starts on the button {:?}",
                    case.name,
                    button.label().or_else(|| button.icon_name())
                ));
            }
            Some(_) => {}
            None => problems.push(format!("{}: no initial focus", case.name)),
        }
        h.shot(&format!("form-{}-{suffix}", case.name));
        form.force_close();
        assert!(
            pump(PATIENCE_SECS, &|| dialog().is_none()),
            "{} did not close",
            case.name
        );
        pump(1, &|| false);
    }
    problems
}

/// The files the forms of [`FORMS`] need.
fn form_files(h: &Harness) {
    let left = h.root.join("left");
    // An empty ZIP archive.
    let mut zip = vec![b'P', b'K', 5, 6];
    zip.resize(22, 0);
    std::fs::write(left.join("c.zip"), zip).unwrap();
    std::fs::write(left.join("part.001"), "1").unwrap();
    std::fs::write(left.join("part.002"), "2").unwrap();
    std::fs::write(
        left.join("sums.sha256"),
        format!("{}  a.txt\n", "0".repeat(64)),
    )
    .unwrap();
    h.window.dispatch(Msg::Refresh);
    assert!(pump(PATIENCE_SECS, &|| {
        let state = h.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.listing.entries.iter().any(|e| e.name == "sums.sha256")
    }));
    // Rename edits in the row in Full view; Thumbnails view has the dialog.
    h.window.dispatch(Msg::SetViewMode("thumbnails".to_owned()));
    pump(1, &|| false);
}

/// Every form fits a window 360 px wide and starts on a field, not on a button.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn forms_fit_a_narrow_window_and_start_on_a_field() {
    let h = Harness::sized("formsnarrow", 360, 700);
    form_files(&h);
    let problems = check_forms(&h, 360, "narrow");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The same forms at the usual size (and their screenshots).
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn forms_start_on_a_field_in_a_normal_window() {
    let h = Harness::sized("formsnormal", 1100, 750);
    form_files(&h);
    let problems = check_forms(&h, 1100, "normal");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// With `LCMD_SHOT_DIR` set, saves the progress window.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn progress_window_screenshots() {
    let h = Harness::new("progressshot");
    let ops = h.window.operations();
    ops.test_progress_update(Side::Left, &Location::local(h.root.join("left/a.txt")));
    let progress = ops.test_progress_window().expect("progress window");
    assert!(pump(PATIENCE_SECS, &|| progress.is_mapped()));
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    for (scheme, suffix) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        pump(1, &|| false);
        crate::devtools::window_texture(&progress)
            .expect("window texture")
            .save_to_png(std::path::Path::new(&dir).join(format!("progress-{suffix}.png")))
            .expect("PNG");
    }
}

/// The answer field of a question has the focus, not the default answer, even
/// when the default is set after it.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_question_with_an_answer_field_starts_in_the_field() {
    let h = Harness::new("answerfocus");
    let question = crate::dialogs::question_dialog::QuestionDialog::new(Some("Name?"), None);
    let entry = gtk::Entry::new();
    question.set_extra_child(Some(&entry));
    crate::dialogs::dialog_defaults::initial_focus(&question, &entry);
    question.add_response("cancel", "Cancel");
    question.add_response("save", "Save");
    question.set_default_response(Some("save"));
    question.set_close_response("cancel");
    question.present(Some(&h.window));
    assert!(pump(PATIENCE_SECS, &|| entry.is_mapped()));
    pump(1, &|| false);
    let focus = gtk::prelude::GtkWindowExt::focus(&h.window).expect("focus");
    assert!(
        focus == entry || focus.is_ancestor(&entry),
        "focus on {}",
        focus.type_().name()
    );
    question.force_close();
}

/// Properties starts in the name field, not on Cancel. With `LCMD_SHOT_DIR`
/// set it also saves the Permissions page in a narrow window.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn properties_start_in_the_name_field() {
    let h = Harness::sized("propsfocus", 360, 700);
    h.activate("context-properties");
    let dialog = || adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window);
    let in_name = || {
        gtk::prelude::GtkWindowExt::focus(&h.window).is_some_and(|focus| {
            std::iter::successors(Some(focus), WidgetExt::parent)
                .any(|widget| widget.widget_name() == "properties-name")
        })
    };
    assert!(
        pump(PATIENCE_SECS, &in_name),
        "focus on {:?}",
        gtk::prelude::GtkWindowExt::focus(&h.window).map(|f| f.widget_name())
    );
    let root: gtk::Widget = dialog().expect("Properties").upcast();
    let stack = find(&root, &|widget| widget.widget_name() == "properties-stack")
        .and_downcast::<adw::ViewStack>()
        .expect("pages");
    stack.set_visible_child_name("permissions");
    pump(1, &|| false);
    h.shot("properties-permissions-narrow");
}

/// What is wrong with the width of the page, popovers included: nothing may
/// lie outside a window `width` px wide (what a list scrolls sideways may).
fn check_page(h: &Harness, width: i32, name: &str) -> Vec<String> {
    let mut problems = Vec::new();
    pump(1, &|| false);
    h.shot(name);
    let window: gtk::Widget = h.window.clone().upcast();
    if window.width() > width {
        problems.push(format!("{name}: the window grew to {} px", window.width()));
    }
    let right = f32::from(u16::try_from(window.width()).unwrap_or(u16::MAX)) + 0.5;
    if let Some(page) = crate::window::inline_host::top_id(&h.window)
        && let Some(content) = crate::window::inline_host::content(&h.window, page)
    {
        let minimum = content.measure(gtk::Orientation::Horizontal, -1).0;
        if minimum > window.width() {
            problems.push(format!(
                "{name}: the page needs {minimum} px of {}",
                window.width()
            ));
        }
    }
    let mut menus = Vec::new();
    for_each(&window, &mut |widget| {
        if !widget.is_mapped() || !widget.is_child_visible() {
            return;
        }
        if let Some(menu) = widget.downcast_ref::<gtk::MenuButton>() {
            menus.push(menu.clone());
        }
        // What is typed stays readable.
        if (widget.is::<gtk::Entry>() || widget.is::<gtk::SearchEntry>()) && widget.width() < 120 {
            problems.push(format!(
                "{name}: an entry {:?} px wide ({})",
                widget.width(),
                widget.widget_name()
            ));
        }
        let scrolled_sideways = widget
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .is_some_and(|scroller| scroller.hscrollbar_policy() != gtk::PolicyType::Never);
        if (widget.is::<gtk::Button>() || widget.is::<gtk::Entry>())
            && !scrolled_sideways
            && let Some(rect) = widget.compute_bounds(&window)
            && rect.width() > 0.0
            && (rect.x() < -0.5 || rect.x() + rect.width() > right)
        {
            let label = widget
                .downcast_ref::<gtk::Button>()
                .and_then(|button| button.label().or_else(|| button.icon_name()));
            problems.push(format!(
                "{name}: cut off: {} {label:?} at {rect:?}",
                widget.type_().name()
            ));
        }
    });
    for menu in menus {
        let Some(popover) = menu.popover() else {
            continue;
        };
        let minimum = popover.measure(gtk::Orientation::Horizontal, -1).0;
        if minimum > width {
            problems.push(format!("{name}: a popover needs {minimum} px"));
        }
    }
    problems
}

/// Opens every tool page (and the quick view) in a window `width` px wide.
fn check_pages(h: &Harness, width: i32, suffix: &str) -> Vec<String> {
    std::fs::write(h.root.join("left/data.json"), r#"{"a": 1, "b": [true]}"#).unwrap();
    h.window.dispatch(Msg::Refresh);
    assert!(pump(PATIENCE_SECS, &|| {
        let state = h.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.listing.entries.iter().any(|e| e.name == "data.json")
    }));
    let mut problems = Vec::new();
    for (name, cursor, action) in [
        ("viewer", "data.json", "view"),
        ("search", "a.txt", "file-search"),
        ("synchronize", "a.txt", "synchronize"),
        ("compare", "a.txt", "compare"),
        ("multi-rename", "a.txt", "multi-rename"),
        ("preferences", "a.txt", "preferences"),
    ] {
        h.select(cursor);
        h.activate(action);
        if !pump(PATIENCE_SECS, &|| {
            crate::window::inline_host::top_id(&h.window).is_some()
        }) {
            problems.push(format!("{name}: did not open"));
            continue;
        }
        pump(2, &|| false);
        problems.extend(check_page(h, width, &format!("page-{name}-{suffix}")));
        let page = crate::window::inline_host::top_id(&h.window).unwrap();
        crate::window::inline_host::close(&h.window, page);
        pump(1, &|| false);
    }
    for section in ["general", "toolbar", "user-commands", "keyboard"] {
        let (close, root) = crate::settings::test_open_page(&h.window, section);
        pump(2, &|| false);
        problems.extend(check_page(
            h,
            width,
            &format!("page-prefs-{section}-{suffix}"),
        ));
        if section == "general" {
            // The chosen value wraps; the list of choices keeps its own
            // items (with the check mark).
            let row = find(&root, &|widget| widget.is::<adw::ComboRow>())
                .and_downcast::<adw::ComboRow>()
                .expect("a drop-down row");
            assert!(row.list_factory().is_some() && row.list_factory() != row.factory());
        }
        if section == "keyboard" {
            let shortcut = find(&root, &|widget| {
                widget
                    .downcast_ref::<gtk::Button>()
                    .is_some_and(|button| button.label().as_deref() == Some("F5"))
            })
            .and_downcast::<gtk::Button>()
            .expect("the shortcut of Copy");
            shortcut.emit_clicked();
            problems.extend(check_dialog(h, width, &format!("choose-key-{suffix}")));
        }
        if section == "user-commands" {
            let add = find(&root, &|widget| widget.widget_name() == "user-commands-add")
                .and_downcast::<gtk::Button>()
                .expect("Add command");
            add.emit_clicked();
            problems.extend(check_dialog(
                h,
                width,
                &format!("form-user-command-{suffix}"),
            ));
        }
        close();
        pump(1, &|| false);
    }
    h.select("data.json");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("quick-view");
    pump(2, &|| false);
    problems.extend(check_page(h, width, &format!("quick-view-{suffix}")));
    problems
}

/// The open dialog fits the window; it is closed afterwards.
fn check_dialog(h: &Harness, width: i32, name: &str) -> Vec<String> {
    let dialog = || adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window);
    if !pump(PATIENCE_SECS, &|| dialog().is_some_and(|d| d.is_mapped())) {
        return vec![format!("{name}: did not open")];
    }
    pump(1, &|| false);
    h.shot(name);
    let dialog_now = dialog().unwrap();
    let content = dialog_now.child().expect("content");
    let mut problems = Vec::new();
    let minimum = content.measure(gtk::Orientation::Horizontal, -1).0;
    if minimum > width || content.width() > width {
        problems.push(format!("{name}: needs {minimum} px"));
    }
    dialog_now.force_close();
    pump(1, &|| false);
    problems
}

/// The tool pages and the quick view fit a window 360 px wide. (The test
/// display takes 10 px of a window for its borders, hence 370.)
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn tool_pages_fit_a_narrow_window() {
    // Xvfb without a window manager takes 10 px of the size for the frame of
    // the client decorations; Windows gives the window all it asks for.
    let asked = if cfg!(windows) { 360 } else { 370 };
    let h = Harness::sized("pagesnarrow", asked, 700);
    let problems = check_pages(&h, 360, "narrow");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The minimum width of every tool page stays within 360 px in every
/// language, and its minimum height within the window, with three window
/// buttons in the title bar: a longer title or
/// back button must not push the right edge of a page out of the window.
/// gettext picks the language from the environment, so each language runs in a
/// child process of its own (a few at a time).
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn tool_pages_fit_a_narrow_window_in_every_language() {
    const CHILD: &str = "LCMD_TEST_PAGES_LANGUAGE";
    let module = module_path!().split_once("::").expect("crate name").1;
    let name = format!("{module}::tool_pages_fit_a_narrow_window_in_every_language");
    if let Ok(language) = std::env::var(CHILD) {
        let dir = crate::i18n::locale_dir().expect("catalogs");
        assert_eq!(crate::i18n::init_with(Some(&dir), &language), None);
        check_page_widths(&language);
        // Untranslated pages would pass without having been measured. Asked
        // after GTK started: on Unix gettext translates only once the locale
        // is set.
        assert_ne!(crate::i18n::gettext("Cancel"), "Cancel", "{language}");
        return;
    }
    // gettext ignores LANGUAGE in the C locale: any real one will do. Windows
    // has no `locale` command and takes LANGUAGE as it is.
    let locale = (!cfg!(windows)).then(|| {
        let installed = std::process::Command::new("locale")
            .arg("-a")
            .output()
            .expect("locale -a");
        String::from_utf8_lossy(&installed.stdout)
            .lines()
            .find(|name| name.to_lowercase().contains("utf") && !name.starts_with("C."))
            .expect("a UTF-8 locale")
            .to_owned()
    });
    let languages: Vec<&str> = include_str!("../../../../../po/LINGUAS")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .flat_map(str::split_whitespace)
        .collect();
    assert!(languages.contains(&"de") && languages.contains(&"hu"));
    let exe = std::env::current_exe().unwrap();
    let mut failures = Vec::new();
    for some in languages.chunks(6) {
        let children: Vec<_> = some
            .iter()
            .map(|language| {
                let child = std::process::Command::new(&exe)
                    .args(["--ignored", "--exact", &name, "--nocapture"])
                    .env(CHILD, language)
                    .env("LANGUAGE", language)
                    .envs(locale.iter().map(|locale| ("LC_ALL", locale)))
                    .env_remove("LCMD_LANGUAGE_APPLIED")
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .expect("child test");
                (language, child)
            })
            .collect();
        for (language, child) in children {
            let output = child.wait_with_output().expect("child test");
            let printed = String::from_utf8_lossy(&output.stdout);
            let found: Vec<_> = printed
                .lines()
                .filter(|line| line.starts_with("width: "))
                .collect();
            // "1 passed": a wrong test name would run nothing and succeed.
            if !output.status.success() || !printed.contains("1 passed") {
                failures.push(format!(
                    "{language}: {}\n{}",
                    found.join("\n"),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The minimum widths that exceed `width`: of the window's content and of the
/// content of every breakpoint bin. Such a bin (and a window with breakpoints)
/// does not report the minimum of its content; what does not fit is cut off.
/// Hidden pages of a stack count, they widen the visible one.
fn too_wide(h: &Harness, width: i32, name: &str) -> Vec<String> {
    let content = adw::prelude::AdwApplicationWindowExt::content(&h.window).expect("content");
    let mut roots = vec![content.clone()];
    for_each(&content, &mut |widget| {
        if let Some(bin) = widget.downcast_ref::<adw::BreakpointBin>()
            && bin.is_mapped()
        {
            roots.extend(bin.child());
        }
    });
    roots
        .iter()
        .map(|root| root.measure(gtk::Orientation::Horizontal, -1).0)
        .filter(|minimum| *minimum > width)
        .map(|minimum| format!("{name}: needs {minimum} px"))
        .collect()
}

/// The same for heights, at the width each widget has: what needs more than
/// the window (or its breakpoint bin) is high is cut off at the bottom.
fn too_tall(h: &Harness, name: &str) -> Vec<String> {
    let content = adw::prelude::AdwApplicationWindowExt::content(&h.window).expect("content");
    let mut roots = vec![(content.clone(), content.clone())];
    for_each(&content, &mut |widget| {
        if let Some(bin) = widget.downcast_ref::<adw::BreakpointBin>()
            && bin.is_mapped()
            && let Some(child) = bin.child()
        {
            roots.push((child, widget.clone()));
        }
    });
    roots
        .iter()
        .filter_map(|(root, space)| {
            let minimum = root.measure(gtk::Orientation::Vertical, space.width()).0;
            (minimum > space.height())
                .then(|| format!("{name}: needs {minimum} px of {} in height", space.height()))
        })
        .collect()
}

/// One language of the test above.
fn check_page_widths(language: &str) {
    let width = 360;
    // The test display takes 10 px of a window for its borders, Windows none.
    let asked = if cfg!(windows) { width } else { width + 10 };
    let h = Harness::sized(&format!("pages{language}"), asked, 700);
    gtk::Settings::default()
        .expect("settings")
        .set_gtk_decoration_layout(Some("icon:minimize,maximize,close"));
    let mut problems = Vec::new();
    // Preferences shows the list of its pages here. What a page holds is not
    // checked: several of its editors are wider than a narrow window.
    for (name, action) in [
        ("viewer", "view"),
        ("search", "file-search"),
        ("synchronize", "synchronize"),
        ("compare", "compare"),
        ("multi-rename", "multi-rename"),
        ("preferences", "preferences"),
    ] {
        h.select("a.txt");
        h.activate(action);
        assert!(
            pump(PATIENCE_SECS, &|| {
                crate::window::inline_host::top_id(&h.window).is_some()
            }),
            "{name}: did not open"
        );
        pump(1, &|| false);
        problems.extend(check_page(&h, width, &format!("{name}-{language}-{width}")));
        problems.extend(too_wide(&h, width, name));
        problems.extend(too_tall(&h, name));
        let page = crate::window::inline_host::top_id(&h.window).unwrap();
        crate::window::inline_host::close(&h.window, page);
        pump(1, &|| false);
    }
    // How narrow entries get beside long labels is not what this test is
    // about (the English pages are checked for it above).
    problems.retain(|problem| !problem.contains(": an entry "));
    for problem in &problems {
        println!("width: {problem}");
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The same at the usual size (and their screenshots).
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn tool_pages_fit_a_normal_window() {
    let h = Harness::sized("pagesnormal", 1100, 750);
    let problems = check_pages(&h, 1100, "normal");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// In a window too low for the whole Copy form, the fields scroll and the
/// buttons stay in view; they were cut off below the window's edge.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn copy_form_keeps_its_buttons_in_a_low_window() {
    let h = Harness::sized("dialoglow", 700, 420);
    let ops = h.window.operations();
    h.activate("copy");
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_form()
        .is_some_and(|form| form.is_mapped())));
    let form = ops.test_form().unwrap();
    assert!(pump(PATIENCE_SECS, &|| form
        .child()
        .is_some_and(|c| c.width() > 0)));
    pump(1, &|| false);
    h.shot("shot-copy-form-low");
    let mut found = Vec::new();
    buttons(form.upcast_ref(), &mut found);
    let copy = found
        .into_iter()
        .find(|button| button.label().is_some_and(|label| label == "Copy"))
        .expect("the Copy button");
    let window: &gtk::Widget = h.window.upcast_ref();
    let rect = bounds(copy.upcast_ref(), window);
    let height = f32::from(u16::try_from(window.height()).unwrap_or(u16::MAX));
    assert!(
        rect.y() >= 0.0 && rect.y() + rect.height() <= height,
        "Copy at {rect:?} in a window {height} px high"
    );
    form.close();
}

/// The windows, pages and dialogs that are open over the panels.
fn open_tools(h: &Harness) -> Vec<gtk::Widget> {
    let mut tools: Vec<gtk::Widget> = Vec::new();
    tools
        .extend(adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window).map(Cast::upcast));
    if let Some(id) = crate::window::inline_host::top_id(&h.window) {
        tools.extend(crate::window::inline_host::content(&h.window, id));
    }
    for own in gtk::Window::list_toplevels() {
        if own.is_visible() && &own != h.window.upcast_ref::<gtk::Widget>() {
            tools.push(own);
        }
    }
    tools
}

fn close_tools(h: &Harness) {
    if let Some(dialog) = adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window) {
        dialog.force_close();
    }
    while let Some(id) = crate::window::inline_host::top_id(&h.window) {
        crate::window::inline_host::close(&h.window, id);
    }
    for own in gtk::Window::list_toplevels() {
        if own.is_visible()
            && &own != h.window.upcast_ref::<gtk::Widget>()
            && let Ok(own) = own.downcast::<gtk::Window>()
        {
            own.close();
        }
    }
}

/// Opens and closes each of `tools` (the file the cursor is on and the action)
/// and returns those that something keeps once they are closed. Every one kept
/// took its widgets and models along, up to some megabytes each time.
fn check_freed(h: &Harness, tools: impl Iterator<Item = (&'static str, &'static str)>) {
    let settle = || {
        let started = std::time::Instant::now();
        pump(1, &|| started.elapsed().as_millis() > 250);
    };
    let mut problems = Vec::new();
    for (cursor, action) in tools {
        h.select(cursor);
        h.activate(action);
        if !pump(PATIENCE_SECS, &|| {
            open_tools(h).iter().any(gtk::prelude::WidgetExt::is_mapped)
        }) {
            problems.push(format!("{action}: did not open"));
            continue;
        }
        settle();
        let mut widgets = Vec::new();
        for tool in open_tools(h) {
            for_each(&tool, &mut |widget| {
                // GTK's tooltip, one for the whole display, sits in the window
                // the pointer is over and outlives it: not the tool's widget.
                let mut at = Some(widget.clone());
                while let Some(current) = at {
                    if current.type_().name() == "GtkTooltipWindow" {
                        return;
                    }
                    at = current.parent();
                }
                widgets.push((widget.type_().name(), widget.downgrade()));
            });
        }
        close_tools(h);
        pump(PATIENCE_SECS, &|| {
            open_tools(h).is_empty() && widgets.iter().all(|(_, widget)| widget.upgrade().is_none())
        });
        let mut kept: Vec<_> = widgets
            .iter()
            .filter(|(_, widget)| widget.upgrade().is_some())
            .map(|(name, _)| *name)
            .collect();
        if !kept.is_empty() {
            let count = kept.len();
            kept.truncate(4);
            problems.push(format!(
                "{action}: {count} of {} widgets are left: {kept:?}",
                widgets.len()
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("; "));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closed_forms_are_freed() {
    let h = Harness::new("closedforms");
    form_files(&h);
    check_freed(&h, FORMS.iter().map(|case| (case.cursor, case.action)));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closed_tools_are_freed() {
    let h = Harness::new("closedtools");
    let tools = [
        ("a.txt", "view"),
        ("a.txt", "compare"),
        ("a.txt", "file-search"),
        ("a.txt", "multi-rename"),
        ("a.txt", "synchronize"),
        ("a.txt", "delete"),
        ("a.txt", "delete-permanent"),
        ("a.txt", "new-disk-image"),
        ("a.txt", "open-with-other"),
        ("a.txt", "network-locations"),
        ("a.txt", "preferences"),
        ("a.txt", "shortcuts"),
        ("a.txt", "about"),
    ];
    check_freed(&h, tools.into_iter());
}
