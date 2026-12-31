//! The About dialog: lcmd's licence and source code, and a row (and a link on
//! the legal page) that leads to the licences of the libraries it uses
//! (`window::licenses`). There are hundreds of those, so nothing about them is
//! built with the dialog. Never give each its own legal section: libadwaita
//! 1.7 (the `AppImage`, the .deb) rebuilds the whole legal page for every one
//! added, and the About window took over 4 s to open.

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};

pub const APP_ID: &str = "io.github.mrgryzon.lcmd";
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// Where to donate: in the Help menu and in this dialog.
pub(crate) const GITHUB_SPONSORS: &str = "https://github.com/sponsors/mrgryzon";
pub(crate) const KO_FI: &str = "https://ko-fi.com/mrgryzon";
/// The address of the dialog's own row and link that show the third-party licences.
pub(crate) const LICENSES_LINK: &str = "lcmd-licenses:";

pub fn dialog() -> adw::AboutDialog {
    let dialog = adw::AboutDialog::builder()
        .application_name("lcmd")
        .application_icon(APP_ID)
        .version(lcmd_core::VERSION)
        .developer_name("lcmd contributors")
        .copyright("© 2026 lcmd contributors")
        .license_type(gtk::License::Gpl30)
        .website(REPOSITORY)
        .issue_url(format!("{REPOSITORY}/issues"))
        .build();
    // Troubleshooting: the facts about this run and the latest events, to
    // copy or save and attach to a bug report (library warnings may still name files or servers: read it first).
    dialog.set_debug_info(&crate::diagnostics::debug_info());
    dialog.set_debug_info_filename("lcmd-debug-info.txt");
    dialog.add_link(&gettext("Source code"), REPOSITORY);
    dialog.add_link(
        &gettext("Releases and source archives"),
        &format!("{REPOSITORY}/releases"),
    );
    dialog.add_link(&gettext("Donate with GitHub Sponsors"), GITHUB_SPONSORS);
    dialog.add_link(&gettext("Donate with Ko-fi"), KO_FI);
    // Two ways in. The row (on the "Details" page) is the one for the keyboard:
    // Tab does not reach a link in the legal page's selectable text. The link
    // is where the licences are looked for.
    let licenses = gettext("Third-party licenses");
    dialog.add_link(&licenses, LICENSES_LINK);
    dialog.add_legal_section(
        &licenses,
        None,
        gtk::License::Custom,
        Some(&licenses_markup()),
    );
    // The rows are in the widget tree only once the dialog is on screen.
    dialog.connect_map(move |dialog| lead_inside(dialog.upcast_ref(), &licenses));
    dialog.connect_activate_link(|dialog, uri| {
        if uri == LICENSES_LINK {
            super::licenses::show(dialog);
            return true;
        }
        // Elsewhere the dialog opens the address itself.
        if !cfg!(any(windows, test)) {
            return false;
        }
        open_address(dialog, uri);
        true
    });
    dialog
}

/// `add_link` marks every row as leaving the program; the licences stay in
/// it, so their row gets the arrow of a subpage. (Does nothing if libadwaita
/// builds its rows differently: the row then works with the other arrow.)
fn lead_inside(root: &gtk::Widget, title: &str) {
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(row) = widget.downcast_ref::<adw::PreferencesRow>()
            && row.title() == title
        {
            replace_icon(row.upcast_ref());
            return;
        }
        lead_inside(&widget, title);
        child = widget.next_sibling();
    }
}

fn replace_icon(root: &gtk::Widget) {
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(image) = widget.downcast_ref::<gtk::Image>()
            && image.icon_name().as_deref() == Some("adw-external-link-symbolic")
        {
            image.set_icon_name(Some("go-next-symbolic"));
        }
        replace_icon(&widget);
        child = widget.next_sibling();
    }
}

/// The text of the legal page's entry for the third-party licences.
fn licenses_markup() -> String {
    // Translators: Pango markup; keep the <a> tag.
    gettext("<a href=\"{address}\">Show the libraries and crates lcmd uses</a>")
        .fill(&[("address", &LICENSES_LINK)])
}

/// Opens a web address with lcmd's own launcher, which on Windows (where the
/// dialog's own way, GIO, cannot start every Store app) and in the pages of
/// the licences is the only way.
pub(crate) fn open_address(parent: &impl IsA<gtk::Widget>, uri: &str) {
    let context = crate::launch::launch_context::for_widget(parent);
    let weak = parent.upcast_ref::<gtk::Widget>().downgrade();
    super::help::launch(uri, &context, move |result| {
        if let Err(error) = result
            && let Some(parent) = weak.upgrade()
        {
            let text =
                gettext("Cannot open the link: {error}").fill(&[("error", &error.message())]);
            let question = QuestionDialog::new(None, Some(&text));
            question.add_response("close", &gettext("Close"));
            question.set_close_response("close");
            question.present(Some(&parent));
        }
    });
}
