//! The notice shown when an archive is opened whose member names had to be
//! changed to be safe (`lcmd_core::vfs::archive::member_names`), or whose
//! members were skipped because their names cannot be shown, and the dialog
//! that lists the names as stored and as shown.

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::vfs::archive::member_names::NameReport;
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;

/// The text of the notice for `report`, or `None` when nothing was changed or
/// skipped.
pub(crate) fn notice_text(report: &NameReport) -> Option<String> {
    let renamed = (report.renamed_count > 0).then(|| {
        ngettext(
            // Translators: shown when an archive is opened; names of its
            // members that could not be shown as stored (such as
            // "../../etc/passwd") are shown under safe names.
            "{n} name in this archive was changed to be safe.",
            "{n} names in this archive were changed to be safe.",
            report.renamed_count as u64,
        )
        .fill(&[("n", &report.renamed_count.to_string())])
    });
    let skipped = (report.skipped_count > 0).then(|| {
        ngettext(
            // Translators: shown when an archive is opened; members whose
            // names cannot be shown at all (a NUL character, too long) are left out.
            "{n} member was left out: its name cannot be shown.",
            "{n} members were left out: their names cannot be shown.",
            report.skipped_count as u64,
        )
        .fill(&[("n", &report.skipped_count.to_string())])
    });
    match (renamed, skipped) {
        (None, None) => None,
        (Some(text), None) | (None, Some(text)) => Some(text),
        (Some(renamed), Some(skipped)) => Some(format!("{renamed} {skipped}")),
    }
}

/// The lines of the details: each changed name as stored and as shown, then
/// each skipped name with the reason.
pub(crate) fn details_text(report: &NameReport) -> String {
    let mut lines = Vec::new();
    for renamed in &report.renamed {
        // Translators: one line of the list of changed names of an archive:
        // {stored} is the name in the archive, {shown} the name lcmd shows.
        lines.push(gettext("{stored} → {shown}").fill(&[
            ("stored", &renamed.stored),
            ("shown", &renamed.shown.to_string_lossy()),
        ]));
    }
    if report.renamed_count > report.renamed.len() {
        let more = report.renamed_count - report.renamed.len();
        lines.push(
            ngettext(
                "… and {n} more changed name",
                "… and {n} more changed names",
                more as u64,
            )
            .fill(&[("n", &more.to_string())]),
        );
    }
    for skipped in &report.skipped {
        // Translators: one line of the list of members of an archive that are
        // left out: {stored} is the name in the archive, {reason} why.
        lines.push(gettext("{stored}: left out, {reason}").fill(&[
            ("stored", &skipped.stored),
            ("reason", &skipped.reason.text()),
        ]));
    }
    if report.skipped_count > report.skipped.len() {
        let more = report.skipped_count - report.skipped.len();
        lines.push(
            ngettext(
                "… and {n} more member left out",
                "… and {n} more members left out",
                more as u64,
            )
            .fill(&[("n", &more.to_string())]),
        );
    }
    lines.join("\n")
}

/// Shows the notice about `report` for the archive named `archive` (the
/// window shows it once per archive).
pub(crate) fn notify(window: &LcmdWindow, archive: &str, report: NameReport) {
    let Some(text) = notice_text(&report) else {
        return;
    };
    let archive = archive.to_owned();
    window.notify(crate::window::notice::Notice::new(text).timeout(10).action(
        gettext("Details"),
        move |window| {
            show_details(window, &archive, &report);
        },
    ));
}

/// The dialog that lists the changed and skipped names of an archive.
pub(crate) fn show_details(window: &LcmdWindow, archive: &str, report: &NameReport) {
    let dialog = QuestionDialog::new(
        Some(&gettext("Changed names")),
        Some(
            &gettext(
                "Some names in “{archive}” cannot be used as stored, so they are shown under safe names. Copying and unpacking use the names shown.",
            )
            .fill(&[("archive", &archive)]),
        ),
    );
    dialog.set_widget_name("archive-names-dialog");
    let view = gtk::TextView::new();
    view.set_editable(false);
    view.set_cursor_visible(true);
    view.set_monospace(true);
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_top_margin(6);
    view.set_bottom_margin(6);
    view.set_left_margin(6);
    view.set_right_margin(6);
    view.buffer().set_text(&details_text(report));
    view.update_property(&[gtk::accessible::Property::Label(&gettext("Changed names"))]);
    view.set_widget_name("archive-names-list");
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&view)
        .min_content_height(200)
        .max_content_height(400)
        .propagate_natural_height(true)
        .build();
    scrolled.add_css_class("card");
    dialog.set_extra_child(Some(&scrolled));
    dialog.add_response("close", &gettext("Close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(window));
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcmd_core::vfs::archive::member_names::NameRefusal;
    use std::path::Path;

    #[test]
    fn notice_counts_renamed_and_skipped_members() {
        let mut report = NameReport::default();
        assert_eq!(notice_text(&report), None);
        report.renamed(b"/etc/x", Path::new("etc/x"));
        assert_eq!(
            notice_text(&report).as_deref(),
            Some("1 name in this archive was changed to be safe.")
        );
        report.renamed(b"../y", Path::new("(outside the archive)/y"));
        report.skipped(b"a\0b", NameRefusal::Nul);
        assert_eq!(
            notice_text(&report).as_deref(),
            Some(
                "2 names in this archive were changed to be safe. 1 member was left out: its name cannot be shown."
            )
        );
        let details = details_text(&report);
        assert!(details.contains("/etc/x → etc/x"), "{details}");
        assert!(
            details.contains("../y → (outside the archive)/y"),
            "{details}"
        );
        assert!(
            details.contains("left out, the name contains a NUL character"),
            "{details}"
        );
    }
}
