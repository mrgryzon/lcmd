//! The third-party licences: the libraries lcmd links to and the crates built
//! into it (from `THIRD_PARTY_LICENSES.txt`, see `lcmd_core::third_party`),
//! and the Debian packages an `AppImage` bundles.
//!
//! There are hundreds of components, so nothing is read or built until the
//! About window's "Third-party licenses" row (or the legal
//! page's link) is used: a searchable list of
//! the components, a page for a component (its licence, its source code and
//! its licence files) and a page for a licence text. The list is a
//! `GtkListView`, which builds only the rows in view.

use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use lcmd_core::third_party::{Component, ComponentKind, Notices};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext};

/// Written into the `AppImage` by `packaging/appimage/build-in-container.sh`.
const BUNDLED_PACKAGES: &str = "usr/share/licenses/io.github.mrgryzon.lcmd/BUNDLED_PACKAGES.txt";
/// The widest the pages' content gets.
const WIDTH: i32 = 640;
const HEIGHT: i32 = 640;

/// Shows the list of third-party components over `parent`.
pub(super) fn show(parent: &impl IsA<gtk::Widget>) {
    let navigation = adw::NavigationView::new();
    let dialog = adw::Dialog::builder()
        .title(gettext("Third-party licenses"))
        .content_width(WIDTH)
        .content_height(HEIGHT)
        .child(&navigation)
        .build();
    let (page, search) = list_page(&dialog, &navigation);
    navigation.add(&page);
    dialog.set_focus(Some(&search));
    dialog.present(Some(parent));
}

/// A page with a header bar above `content`.
fn page(title: &str, content: &impl IsA<gtk::Widget>) -> (adw::NavigationPage, adw::ToolbarView) {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(content));
    (adw::NavigationPage::new(&toolbar, title), toolbar)
}

fn list_page(
    dialog: &adw::Dialog,
    navigation: &adw::NavigationView,
) -> (adw::NavigationPage, gtk::SearchEntry) {
    let search = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search by name or license"))
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(6)
        .build();
    crate::a11y::label(&search, &gettext("Search by name or license"));
    let notices = match Notices::embedded() {
        Ok(notices) => Rc::new(notices),
        Err(error) => {
            eprintln!("lcmd: third-party notices are unreadable: {error}");
            let status = adw::StatusPage::builder()
                .icon_name("dialog-error-symbolic")
                .title(gettext("The license notices cannot be read"))
                .build();
            return (page(&gettext("Third-party licenses"), &status).0, search);
        }
    };
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let items: Vec<glib::BoxedAnyObject> = (0..notices.components.len())
        .map(glib::BoxedAnyObject::new)
        .collect();
    store.extend_from_slice(&items);

    let filter = component_filter(&notices, &search);
    let model = gtk::FilterListModel::new(Some(store), Some(filter.clone()));
    let list = component_list(&notices, &model);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    let empty = adw::StatusPage::builder()
        .icon_name("edit-find-symbolic")
        .title(gettext("No components found"))
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&scrolled, Some("list"));
    stack.add_named(&empty, Some("empty"));

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&search);
    if let Some(packages) = bundled_packages() {
        content.append(&bundled_row(dialog, navigation, packages));
    }
    content.append(&stack);

    let open = {
        let navigation = navigation.downgrade();
        let notices = notices.clone();
        let model = model.clone();
        move |position: u32| {
            let Some(navigation) = navigation.upgrade() else {
                return;
            };
            if let Some(component) = component_at(&notices, &model, position) {
                navigation.push(&component_page(&navigation, &notices, component));
            }
        }
    };
    let open = Rc::new(open);
    list.connect_activate({
        let open = open.clone();
        move |_, position| open(position)
    });
    search.connect_activate({
        let open = open.clone();
        move |_| open(0)
    });
    search.connect_search_changed(move |_| {
        filter.changed(gtk::FilterChange::Different);
        let found = model.n_items() > 0;
        stack.set_visible_child_name(if found { "list" } else { "empty" });
    });
    connect_search_keys(dialog, &search, &list);

    let (page, _) = page(&gettext("Third-party licenses"), &content);
    // Typing anywhere on the page searches.
    search.set_key_capture_widget(Some(&page));
    (page, search)
}

/// Escape clears the search, then closes; Down goes into the list.
fn connect_search_keys(dialog: &adw::Dialog, search: &gtk::SearchEntry, list: &gtk::ListView) {
    let weak = dialog.downgrade();
    search.connect_stop_search(move |search| {
        if search.text().is_empty() {
            if let Some(dialog) = weak.upgrade() {
                dialog.close();
            }
        } else {
            search.set_text("");
        }
    });
    let keys = gtk::EventControllerKey::new();
    let list = list.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if matches!(key, gdk::Key::Down | gdk::Key::KP_Down)
            && let Some(list) = list.upgrade()
            && list.grab_focus()
        {
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    search.add_controller(keys);
}

/// Every word typed must be in the name, version or licence, in any case.
fn component_filter(notices: &Rc<Notices>, search: &gtk::SearchEntry) -> gtk::CustomFilter {
    let haystacks: Vec<String> = notices.components.iter().map(haystack).collect();
    let search = search.downgrade();
    gtk::CustomFilter::new(move |item| {
        let Some(index) = item
            .downcast_ref::<glib::BoxedAnyObject>()
            .map(|item| *item.borrow::<usize>())
        else {
            return false;
        };
        search.upgrade().is_none_or(|search| {
            haystacks
                .get(index)
                .is_some_and(|haystack| matches(haystack, &search.text()))
        })
    })
}

fn haystack(component: &Component) -> String {
    format!("{}\n{}", title(component), component.license).to_lowercase()
}

fn matches(haystack: &str, query: &str) -> bool {
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| haystack.contains(word))
}

fn component_at<'a>(
    notices: &'a Notices,
    model: &gtk::FilterListModel,
    position: u32,
) -> Option<&'a Component> {
    let item = model
        .item(position)
        .and_downcast::<glib::BoxedAnyObject>()?;
    let index = *item.borrow::<usize>();
    notices.components.get(index)
}

fn title(component: &Component) -> String {
    match component.kind {
        ComponentKind::Library => {
            // Translators: {name} is the name of a library the program uses.
            gettext("{name} (system library)").fill(&[("name", &component.name)])
        }
        ComponentKind::Crate => component.label(),
    }
}

/// Two lines: name and version, licence.
fn component_list(notices: &Rc<Notices>, model: &gtk::FilterListModel) -> gtk::ListView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
        row.set_margin_top(6);
        row.set_margin_bottom(6);
        row.set_margin_start(6);
        row.set_margin_end(6);
        for class in ["", "caption"] {
            let label = gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .build();
            if !class.is_empty() {
                label.add_css_class(class);
                label.add_css_class("dim-label");
            }
            row.append(&label);
        }
        item.set_child(Some(&row));
    });
    let notices = notices.clone();
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(component) = item
            .item()
            .and_downcast::<glib::BoxedAnyObject>()
            .and_then(|object| notices.components.get(*object.borrow::<usize>()))
        else {
            return;
        };
        let Some(row) = item.child() else {
            return;
        };
        let name = title(component);
        let labels = [
            row.first_child().and_downcast::<gtk::Label>(),
            row.last_child().and_downcast::<gtk::Label>(),
        ];
        for (label, text) in labels.into_iter().zip([&name, &component.license]) {
            if let Some(label) = label {
                label.set_label(text);
            }
        }
        item.set_accessible_label(&format!("{name}, {}", component.license));
    });
    let list = gtk::ListView::new(
        Some(gtk::NoSelection::new(Some(model.clone()))),
        Some(factory),
    );
    list.set_single_click_activate(true);
    list.set_show_separators(true);
    list.add_css_class("rich-list");
    crate::a11y::name_list(&list, &gettext("Components"));
    list
}

/// A row of a boxed list that leads to another page or to the web.
fn link_row(title: &str, subtitle: &str, icon: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(subtitle)
        .activatable(true)
        .build();
    let image = gtk::Image::from_icon_name(icon);
    crate::a11y::hide(&image);
    row.add_suffix(&image);
    row
}

/// The licence, the source code and the licence files of `component`.
fn component_page(
    navigation: &adw::NavigationView,
    notices: &Rc<Notices>,
    component: &Component,
) -> adw::NavigationPage {
    let content = adw::PreferencesPage::new();
    let about = adw::PreferencesGroup::new();
    let license = adw::ActionRow::builder()
        .use_markup(false)
        .title(gettext("License"))
        .subtitle(&component.license)
        .subtitle_selectable(true)
        .build();
    license.add_css_class("property");
    about.add(&license);
    let source = link_row(
        &gettext("Source code"),
        &component.repository,
        "adw-external-link-symbolic",
    );
    let address = component.repository.clone();
    source.connect_activated(move |row| super::about::open_address(row, &address));
    about.add(&source);
    content.add(&about);

    let files = adw::PreferencesGroup::builder()
        .title(gettext("License files"))
        .build();
    for (id, name) in &component.texts {
        let row = link_row(name, "", "go-next-symbolic");
        let navigation = navigation.downgrade();
        let notices = notices.clone();
        // Page titles name the component, as two files often share a name.
        let title = format!("{} – {name}", component.label());
        let id = *id;
        row.connect_activated(move |_| {
            if let Some(navigation) = navigation.upgrade()
                && let Some(text) = notices.texts.get(&id)
            {
                navigation.push(&text_page(&title, text));
            }
        });
        files.add(&row);
    }
    content.add(&files);
    page(&component.label(), &content).0
}

/// A read-only, scrollable, monospace view of `text`, named `name`.
fn text_view(name: &str, text: &str) -> (gtk::ScrolledWindow, gtk::TextView) {
    let view = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    crate::a11y::label(&view, name);
    view.buffer().set_text(text);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&view)
        .build();
    (scrolled, view)
}

/// One licence text.
fn text_page(title: &str, text: &str) -> adw::NavigationPage {
    let (scrolled, view) = text_view(title, text);
    let page = page(title, &scrolled).0;
    page.connect_shown(move |_| {
        view.grab_focus();
    });
    page
}

/// The contents of `BUNDLED_PACKAGES.txt`, in an `AppImage`.
fn bundled_packages() -> Option<String> {
    std::env::var_os("APPDIR")
        .map(|dir| std::path::Path::new(&dir).join(BUNDLED_PACKAGES))
        .and_then(|path| std::fs::read_to_string(path).ok())
}

fn bundled_row(
    dialog: &adw::Dialog,
    navigation: &adw::NavigationView,
    packages: String,
) -> gtk::ListBox {
    let title = gettext("Libraries bundled in this AppImage");
    let row = link_row(&title, "", "go-next-symbolic");
    let navigation = navigation.downgrade();
    let dialog = dialog.downgrade();
    row.connect_activated(move |_| {
        if let Some(navigation) = navigation.upgrade()
            && let Some(dialog) = dialog.upgrade()
        {
            navigation.push(&bundled_page(&dialog, &packages));
        }
    });
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(6)
        .build();
    list.add_css_class("boxed-list");
    list.append(&row);
    list
}

fn bundled_page(dialog: &adw::Dialog, packages: &str) -> adw::NavigationPage {
    let title = gettext("Libraries bundled in this AppImage");
    let intro = gtk::Label::builder()
        .label(bundled_intro())
        .use_markup(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .margin_top(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    let weak = dialog.downgrade();
    intro.connect_activate_link(move |_, address| {
        if let Some(dialog) = weak.upgrade() {
            super::about::open_address(&dialog, address);
        }
        glib::Propagation::Stop
    });
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&intro);
    content.append(&text_view(&title, &bundled_list(packages)).0);
    page(&title, &content).0
}

/// `BUNDLED_PACKAGES.txt` has "package version source source-version" lines
/// and `#` comments; the page lists package and version.
fn bundled_list(packages: &str) -> String {
    let list: Vec<String> = packages
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let package = fields.next()?;
            let version = fields.next().unwrap_or_default();
            Some(format!("{package} {version}"))
        })
        .collect();
    list.join("\n")
}

fn bundled_intro() -> String {
    // Translators: Pango markup; keep the <a> tag. {packages} is a list of
    // package names with versions, one per line.
    let text = gettext(
        "This AppImage contains libraries and data files from the following Debian packages. \
         Their copyright and license files are in usr/share/doc inside the AppImage \
         (see --appimage-extract), and their source packages are published with each \
         <a href=\"{repository}/releases\">release</a>.\n\n{packages}",
    )
    .fill(&[("repository", &super::about::REPOSITORY), ("packages", &"")]);
    text.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_needs_every_word_in_the_name_or_licence() {
        let component = Component {
            kind: ComponentKind::Crate,
            name: "zip".to_owned(),
            version: Some("9.9.0".to_owned()),
            license: "MIT OR Apache-2.0".to_owned(),
            repository: "https://example.org".to_owned(),
            authors: None,
            texts: Vec::new(),
        };
        let haystack = haystack(&component);
        for query in ["", "ZIP", "9.9", "apache", "zip mit"] {
            assert!(matches(&haystack, query), "{query}");
        }
        for query in ["gtk", "zip lgpl"] {
            assert!(!matches(&haystack, query), "{query}");
        }
    }

    #[test]
    fn bundled_list_skips_comments() {
        let list = bundled_list(
            "# package version source version\nlibgtk-4-1 4.14.5 gtk4 4.14.5\n\nlibc6 2.39 glibc 2.39\n",
        );
        assert_eq!(list, "libgtk-4-1 4.14.5\nlibc6 2.39");
    }

    #[test]
    fn bundled_intro_links_the_releases() {
        let intro = bundled_intro();
        assert!(intro.contains("/releases\">"), "{intro}");
        assert!(intro.ends_with('.') && !intro.contains('{'), "{intro}");
    }
}
