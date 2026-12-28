//! F1: the user guide, read in the web browser.

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};
use crate::launch::launch_context;
use crate::window::LcmdWindow;

/// The index of the user guide (`docs/guide/README.md`) in the repository, as it
/// was when this version was released. The version number is raised for a release
/// only, so a build between two releases opens the guide of the last one.
pub(crate) const GUIDE_ADDRESS: &str = concat!(
    env!("CARGO_PKG_REPOSITORY"),
    "/blob/v",
    env!("CARGO_PKG_VERSION"),
    "/docs/guide/README.md"
);

/// Opens the user guide in the default browser; if that fails, a question shows
/// the address and offers to copy it.
pub(crate) fn open_guide(window: &LcmdWindow) {
    let context = launch_context::for_widget(window);
    let weak = window.downgrade();
    launch(GUIDE_ADDRESS, &context, move |result| {
        if let Err(error) = result
            && let Some(window) = weak.upgrade()
        {
            failure_question(error.message()).present(Some(&window));
        }
    });
}

fn failure_question(error: &str) -> QuestionDialog {
    let dialog = QuestionDialog::new(
        Some(&gettext("Could not open the user guide")),
        // The message of a question is selectable, so the address is too.
        Some(
            // Translators: {error} is the system's reason, {address} a web address.
            &gettext(
                "The web browser could not be started: {error}\n\nThe guide is at:\n{address}",
            )
            .fill(&[("error", &error), ("address", &GUIDE_ADDRESS)]),
        ),
    );
    dialog.add_response("close", &gettext("Close"));
    dialog.add_response("copy", &gettext("Copy address"));
    dialog.set_response_appearance("copy", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("copy"));
    dialog.set_close_response("close");
    dialog.connect_response(Some("copy"), |dialog, _| {
        dialog.clipboard().set_text(GUIDE_ADDRESS);
    });
    dialog
}

/// Opens a web address in the default browser.
#[cfg(not(test))]
pub(super) fn launch(
    address: &str,
    context: &gio::AppLaunchContext,
    completed: impl FnOnce(Result<(), glib::Error>) + 'static,
) {
    lcmd_gio::default_open::launch_web_address_async(address, Some(context), completed);
}

#[cfg(test)]
pub(super) use seam::launch;

/// The GUI tests never start a browser: they record the address each launch
/// would have got and can let it fail.
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static ADDRESSES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static FAILING: Cell<bool> = const { Cell::new(false) };
    }

    pub(in crate::window) fn launch(
        address: &str,
        context: &gio::AppLaunchContext,
        completed: impl FnOnce(Result<(), glib::Error>) + 'static,
    ) {
        ADDRESSES.with_borrow_mut(|addresses| addresses.push(address.to_owned()));
        crate::launch::launch_context::seam::record(Some(context));
        completed(if FAILING.get() {
            Err(glib::Error::new(
                gio::IOErrorEnum::Failed,
                "no browser here",
            ))
        } else {
            Ok(())
        });
    }

    /// The addresses of the launches since the last call.
    pub(crate) fn take() -> Vec<String> {
        ADDRESSES.take()
    }

    /// Makes the launches from now on fail, as without a browser.
    pub(crate) fn set_failing(failing: bool) {
        FAILING.set(failing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_address_names_a_file_of_the_repository() {
        // The test binaries run in a copy of `crates/` alone, so the file is
        // looked for when they are built: a moved guide does not compile.
        let guide = include_str!("../../../../docs/guide/README.md");
        assert!(guide.starts_with('#'));
        assert_eq!(
            GUIDE_ADDRESS,
            format!(
                "https://github.com/mrgryzon/lcmd/blob/v{}/docs/guide/README.md",
                env!("CARGO_PKG_VERSION")
            )
        );
    }
}
