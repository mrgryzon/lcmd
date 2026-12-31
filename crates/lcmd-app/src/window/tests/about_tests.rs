//! GUI tests of the About window and of its third-party licences. The browser
//! is a fake (`window::help::seam`): none is ever started. With
//! `LCMD_ABOUT_SCREENSHOTS=DIR` the views are saved as PNGs, in the dark
//! style with `LCMD_ABOUT_DARK=1` and `LCMD_ABOUT_WIDTH` pixels wide.
//! Ignored: each must run in its own process on an isolated X11 display.

use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;
use lcmd_core::third_party::Notices;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::window::about::{REPOSITORY, dialog};
use crate::window::help::seam;

fn start() -> adw::Window {
    gtk::init().expect("GTK");
    adw::init().expect("libadwaita");
    if std::env::var_os("LCMD_ABOUT_DARK").is_some() {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    }
    let width = std::env::var("LCMD_ABOUT_WIDTH")
        .ok()
        .and_then(|width| width.parse().ok())
        .unwrap_or(900);
    let window = adw::Window::builder()
        .default_width(width)
        .default_height(760)
        .build();
    window.present();
    settle(&window);
    window
}

/// Runs the main loop for a while; returns the time it was busy.
fn settle(window: &adw::Window) -> Duration {
    let context = glib::MainContext::default();
    let mut busy = Duration::ZERO;
    let until = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < until {
        let started = Instant::now();
        while context.iteration(false) {}
        busy += started.elapsed();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(window.is_visible());
    busy
}

fn widgets(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone()];
    let mut child = root.first_child();
    while let Some(widget) = child {
        all.extend(widgets(&widget));
        child = widget.next_sibling();
    }
    all
}

fn find<T: IsA<gtk::Widget>>(window: &adw::Window) -> Vec<T> {
    widgets(window.upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<T>().ok())
        .collect()
}

/// The texts of the labels that are on screen.
fn shown_texts(window: &adw::Window) -> Vec<String> {
    find::<gtk::Label>(window)
        .into_iter()
        .filter(WidgetExt::is_mapped)
        .map(|label| label.text().to_string())
        .collect()
}

/// The list row that shows `title` in one of its labels.
fn row(window: &adw::Window, title: &str) -> gtk::ListBoxRow {
    find::<gtk::ListBoxRow>(window)
        .into_iter()
        .find(|row| {
            row.is_mapped()
                && widgets(row.upcast_ref()).iter().any(|widget| {
                    widget
                        .downcast_ref::<gtk::Label>()
                        .is_some_and(|label| label.text() == title)
                })
        })
        .unwrap_or_else(|| panic!("no row {title}: {:?}", shown_texts(window)))
}

fn activate_row(window: &adw::Window, title: &str) -> Duration {
    WidgetExt::activate(&row(window, title));
    settle(window)
}

fn save(window: &adw::Window, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_ABOUT_SCREENSHOTS") else {
        return;
    };
    let texture = crate::devtools::window_texture(window).expect("window texture");
    texture
        .save_to_png(std::path::Path::new(&dir).join(name))
        .expect("PNG");
}

fn press(window: &adw::Window, keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    settle(window);
}

/// The title of the licence list's row for the component at `index`.
fn title(notices: &Notices, index: usize) -> String {
    let component = &notices.components[index];
    match component.kind {
        lcmd_core::third_party::ComponentKind::Library => {
            format!("{} (system library)", component.name)
        }
        lcmd_core::third_party::ComponentKind::Crate => component.label(),
    }
}

/// The view of the licence list and the number of rows it has.
fn components(window: &adw::Window) -> (gtk::ListView, u32) {
    let list = find::<gtk::ListView>(window)
        .into_iter()
        .next()
        .expect("list of components");
    let count = list.model().expect("model").n_items();
    (list, count)
}

/// The label of the legal page that holds the link to the licences.
fn link_label(window: &adw::Window) -> gtk::Label {
    find::<gtk::Label>(window)
        .into_iter()
        .find(|label| label.is_mapped() && label.label().contains("lcmd-licenses:"))
        .unwrap_or_else(|| panic!("no link: {:?}", shown_texts(window)))
}

/// lcmd's own licence is on the standard legal page, the third-party licences
/// are behind a link there, and nothing of them exists before it is used. Then
/// every component is in the list, with its source and licence files.
#[test]
#[ignore = "needs a display; run through tools/test-in-container.sh --ignored"]
fn about_dialog_lists_licence_source_and_third_party_notices() {
    let notices = Notices::embedded().unwrap();
    let count = notices.components.len();
    let first = title(&notices, 0);
    let last = title(&notices, count - 1);
    let window = start();
    let about = dialog();
    assert_eq!(about.license_type(), gtk::License::Gpl30);
    assert_eq!(about.website(), REPOSITORY);
    assert!(REPOSITORY.starts_with("https://github.com/"));
    about.present(Some(&window));
    let shown = settle(&window);
    save(&window, "about-main.png");

    // Nothing about the components is built yet, not even hidden.
    let labels: Vec<String> = find::<gtk::Label>(&window)
        .iter()
        .map(|label| label.label().to_string())
        .collect();
    for index in 0..count {
        let name = title(&notices, index);
        assert!(!labels.iter().any(|label| label.contains(&name)), "{name}");
    }
    assert_eq!(find::<gtk::ListView>(&window).len(), 0);
    assert!(find::<gtk::TextView>(&window).iter().all(|view| {
        let buffer = view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .len()
            < 5000
    }));

    // Links of the dialog go through lcmd's launcher in the tests.
    let address = "https://example.org/a";
    assert!(about.emit_by_name::<bool>("activate-link", &[&address]));
    assert_eq!(seam::take(), [address]);
    // The website's row is on the details page, not on screen here.
    let website = find::<gtk::ListBoxRow>(&window)
        .into_iter()
        .find(|row| {
            widgets(row.upcast_ref()).iter().any(|widget| {
                widget
                    .downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.label().replace('_', "") == "Website")
            })
        })
        .expect("Website row");
    WidgetExt::activate(&website);
    settle(&window);
    assert_eq!(seam::take(), [REPOSITORY]);

    check_details_row(&window, count);

    activate_row(&window, "Legal");
    save(&window, "about-legal.png");
    assert!(
        shown_texts(&window)
            .iter()
            .any(|text| text.contains("GNU General Public License"))
    );
    // Through the dialog's own signal, as a click or Enter does.
    link_label(&window).emit_by_name::<bool>("activate-link", &[&"lcmd-licenses:"]);
    let opened = settle(&window);
    save(&window, "about-licenses.png");
    let (view, listed) = components(&window);
    assert_eq!(listed as usize, count);
    assert!(shown_texts(&window).contains(&first));
    let built = shown_texts(&window).len();
    assert!(built < count, "only the rows in view are built: {built}");

    // Every component is reachable: the model has each one once, in order,
    // and the view scrolls to any of them.
    let model = view.model().unwrap();
    for (at, index) in (0..listed).zip(0..) {
        let item = model
            .item(at)
            .and_downcast::<glib::BoxedAnyObject>()
            .unwrap();
        assert_eq!(*item.borrow::<usize>(), index);
    }
    for index in (0..count).step_by(20).chain([count - 1]) {
        view.scroll_to(
            u32::try_from(index).unwrap(),
            gtk::ListScrollFlags::FOCUS,
            None,
        );
        settle_short(&window);
        let name = title(&notices, index);
        assert!(shown_texts(&window).contains(&name), "{name}");
    }
    assert!(shown_texts(&window).contains(&last));

    let text = check_component(&window, &notices);

    eprintln!("busy: dialog {shown:?}, licences {opened:?}, text {text:?}");
    for (what, busy) in [("dialog", shown), ("licences", opened), ("text", text)] {
        assert!(busy < Duration::from_secs(2), "{what}: {busy:?}");
    }
}

/// The row under "Details" leads to the list too; Escape goes back twice.
fn check_details_row(window: &adw::Window, count: usize) {
    activate_row(window, "Details");
    let entry = row(window, "Third-party licenses");
    row(window, "Donate with GitHub Sponsors");
    row(window, "Donate with Ko-fi");
    save(window, "about-details.png");
    assert!(
        widgets(entry.upcast_ref()).iter().any(|widget| {
            widget
                .downcast_ref::<gtk::Image>()
                .is_some_and(|image| image.icon_name().as_deref() == Some("go-next-symbolic"))
        }),
        "the row is marked as staying in lcmd"
    );
    WidgetExt::activate(&entry);
    settle(window);
    assert_eq!(components(window).1 as usize, count);
    press(window, &["Escape"]);
    press(window, &["Escape"]);
}

/// Searches for a component and checks its page: licence, source code,
/// licence files and a licence text. Returns the time the text took.
fn check_component(window: &adw::Window, notices: &Notices) -> Duration {
    let count = notices.components.len();
    // A component: licence, source code, licence files.
    let zip = notices
        .components
        .iter()
        .find(|component| component.name == "zip")
        .expect("zip");
    let search = find::<gtk::SearchEntry>(window)
        .into_iter()
        .find(WidgetExt::is_mapped)
        .expect("search");
    search.set_text(&format!("ZIP {}", zip.version.as_deref().unwrap()));
    settle(window);
    let (_, found) = components(window);
    assert!(found >= 1 && (found as usize) < count, "{found}");
    search.set_text("no such component anywhere");
    settle(window);
    save(window, "about-nothing-found.png");
    assert!(shown_texts(window).contains(&"No components found".to_owned()));
    search.set_text(&zip.label());
    settle(window);
    search.emit_activate();
    settle(window);
    save(window, "about-component.png");
    let texts = shown_texts(window);
    for expected in [&zip.license, &zip.repository] {
        assert!(texts.contains(expected), "{expected}: {texts:?}");
    }
    activate_row(window, "Source code");
    assert_eq!(seam::take(), std::slice::from_ref(&zip.repository));

    let (id, name) = &zip.texts[0];
    let text = activate_row(window, name);
    save(window, "about-text.png");
    let view = find::<gtk::TextView>(window)
        .into_iter()
        .find(WidgetExt::is_mapped)
        .expect("the licence text");
    let buffer = view.buffer();
    assert_eq!(
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false),
        notices.texts[id]
    );
    assert!(view.has_focus(), "the text can be scrolled with the keys");
    text
}

fn settle_short(window: &adw::Window) {
    let context = glib::MainContext::default();
    let until = Instant::now() + Duration::from_millis(100);
    while Instant::now() < until {
        while context.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(window.is_visible());
}

/// The licences with the keyboard alone: typing searches, Down and Enter open
/// a component, Escape goes back and then closes.
#[test]
#[ignore = "needs a display; run through tools/test-in-container.sh --ignored"]
fn about_third_party_licences_work_with_the_keyboard() {
    let notices = Notices::embedded().unwrap();
    let window = start();
    let about = dialog();
    about.present(Some(&window));
    settle(&window);
    // Tab reaches the row of the details page, Enter follows it.
    activate_row(&window, "Details");
    let entry = row(&window, "Third-party licenses");
    let focused_row = || {
        gtk::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|widget| widget == *entry.upcast_ref::<gtk::Widget>())
    };
    for _ in 0..10 {
        if focused_row() {
            break;
        }
        press(&window, &["Tab"]);
    }
    assert!(focused_row(), "Tab reaches the row");
    press(&window, &["Return"]);
    let search = find::<gtk::SearchEntry>(&window)
        .into_iter()
        .find(WidgetExt::is_mapped)
        .expect("search");
    let focused = || gtk::prelude::GtkWindowExt::focus(&window);
    let in_search = || focused().is_some_and(|widget| widget.is_ancestor(&search));
    assert!(in_search(), "{:?}", focused());

    press(&window, &["g", "t", "k"]);
    assert_eq!(search.text(), "gtk");
    let (list, found) = components(&window);
    assert!(found >= 2);
    press(&window, &["Down"]);
    assert!(
        focused().is_some_and(|widget| widget == list || widget.is_ancestor(&list)),
        "{:?}",
        focused()
    );
    press(&window, &["Down", "Return"]);
    let license = |texts: Vec<String>| texts.contains(&"License files".to_owned());
    assert!(license(shown_texts(&window)), "{:?}", shown_texts(&window));
    press(&window, &["Escape"]);
    assert!(!license(shown_texts(&window)));
    assert_eq!(components(&window).1, found, "the search is kept");

    // Escape in the search clears it, then closes the licences only.
    assert!(search.grab_focus());
    press(&window, &["Escape"]);
    assert_eq!(search.text(), "");
    assert_eq!(components(&window).1 as usize, notices.components.len());
    press(&window, &["Escape"]);
    assert!(
        find::<gtk::ListView>(&window)
            .iter()
            .all(|list| !list.is_mapped())
    );
    assert!(about.is_mapped(), "the About window stays");
}
