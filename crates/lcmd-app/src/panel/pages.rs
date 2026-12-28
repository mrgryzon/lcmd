use std::sync::Arc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::TabState;
use libadwaita as adw;

use super::{PanelView, cursor_comment};
use crate::i18n::{Fill, ngettext};

#[cfg(test)]
use super::DiagnosisPageState;
use super::EntryObject;

/// Below this height of the page area, the error and diagnosis pages drop
/// their icon and margins, so that the reason and Retry are in view.
const LOW_PAGE: i32 = 400;
/// Below this width the error page takes the compact style.
const NARROW_PAGE: i32 = 360;

/// Gives `page` the class of a low page and takes its icon away, or back.
fn set_page_low(page: &adw::StatusPage, low: bool) {
    if low == page.has_css_class("panel-low") {
        return;
    }
    if low {
        page.add_css_class("panel-low");
        page.set_icon_name(None);
    } else {
        page.remove_css_class("panel-low");
        page.set_icon_name(Some("dialog-error-symbolic"));
    }
}

impl PanelView {
    /// Fits the error and diagnosis pages to the room this tab has for them.
    /// Both sizes come from the window, not from the page, so this settles at
    /// once.
    pub(super) fn follow_page_room(&self) {
        let imp = self.imp();
        let (width, height) = (imp.content_stack.width(), imp.content_stack.height());
        if width <= 0 || height <= 0 {
            return;
        }
        let low = height < LOW_PAGE;
        set_page_low(&imp.error_page, low);
        set_page_low(&imp.diagnosis_page, low);
        let compact = low || width < NARROW_PAGE;
        if compact != imp.error_page.has_css_class("compact") {
            if compact {
                imp.error_page.add_css_class("compact");
            } else {
                imp.error_page.remove_css_class("compact");
            }
        }
    }

    /// The Cancel button of the loading page.
    pub fn loading_cancel_button(&self) -> gtk::Button {
        self.active_content()
            .imp()
            .loading_cancel_button
            .get()
            .clone()
    }
    pub fn retry_button(&self) -> gtk::Button {
        self.active_content().imp().retry_button.get().clone()
    }
    /// The error page, when it is the visible page: its title, its
    /// description and whether "Open as administrator" is shown.
    #[cfg(test)]
    pub(crate) fn error_page_state(&self) -> Option<(String, String, bool)> {
        let content = self.active_content();
        let imp = content.imp();
        (imp.content_stack.visible_child_name().as_deref() == Some("error")).then(|| {
            (
                imp.error_page.title().to_string(),
                imp.error_page.description().unwrap_or_default().to_string(),
                imp.elevate_button.is_visible(),
            )
        })
    }
    /// Keys on the error page of the active panel. Up and Down move between
    /// the buttons (a button must have the focus). The mnemonic letter of a
    /// button (the underlined one of its translated label, compared ignoring
    /// case) presses it, plain while a page button has the focus, and with Alt
    /// whenever the active panel shows the page. If both buttons have the same
    /// letter, the first visible one ("Open as administrator") wins. Returns
    /// whether the key was used.
    pub(crate) fn error_page_key(&self, key: gtk::gdk::Key, alt: bool) -> bool {
        let content = self.active_content();
        let imp = content.imp();
        if imp.content_stack.visible_child_name().as_deref() != Some("error") {
            return false;
        }
        let buttons: Vec<gtk::Button> = [imp.elevate_button.get(), imp.retry_button.get()]
            .into_iter()
            .filter(gtk::prelude::WidgetExt::is_visible)
            .collect();
        let pressed = key.to_unicode();
        let press = || {
            let is = |letter: Option<char>| {
                letter
                    .zip(pressed)
                    .is_some_and(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
            };
            if imp.elevate_button.is_visible() && is(imp.elevate_key.get()) {
                imp.elevate_button.emit_clicked();
                true
            } else if is(imp.retry_key.get()) {
                imp.retry_button.emit_clicked();
                true
            } else {
                false
            }
        };
        if alt {
            // Whatever has the focus (GTK mnemonics would also reach the other panel).
            return press();
        }
        let Some(current) = buttons.iter().position(gtk::prelude::WidgetExt::is_focus) else {
            return false;
        };
        match key {
            gtk::gdk::Key::Up | gtk::gdk::Key::KP_Up => {
                buttons[current.saturating_sub(1)].grab_focus();
            }
            gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down => {
                buttons[(current + 1).min(buttons.len() - 1)].grab_focus();
            }
            // Other letters would start a search in a list that is not shown.
            _ => return press() || pressed.is_some_and(char::is_alphanumeric),
        }
        true
    }
    /// The "Open as administrator" button of the error page (shown for a
    /// local location that could not be read for lack of permission).
    pub fn elevate_button(&self) -> gtk::Button {
        self.active_content().imp().elevate_button.get().clone()
    }
    /// What the page that explains a partition that cannot be browsed shows,
    /// when it is the visible page: its title, the rows (widget name without
    /// the `diagnosis-` prefix, value) and whether Retry is visible.
    #[cfg(test)]
    pub(crate) fn diagnosis_page_state(&self) -> Option<DiagnosisPageState> {
        fn rows(widget: &gtk::Widget, out: &mut Vec<(String, String)>) {
            if let Some(row) = widget.downcast_ref::<adw::ActionRow>()
                && let Some(name) = row.widget_name().strip_prefix("diagnosis-")
            {
                out.push((
                    name.to_owned(),
                    adw::prelude::ActionRowExt::subtitle(row)
                        .unwrap_or_default()
                        .to_string(),
                ));
            }
            let mut child = widget.first_child();
            while let Some(found) = child {
                rows(&found, out);
                child = found.next_sibling();
            }
        }
        let content = self.active_content();
        let imp = content.imp();
        if imp.content_stack.visible_child_name().as_deref() != Some("diagnosis") {
            return None;
        }
        let mut found = Vec::new();
        rows(imp.diagnosis_groups.upcast_ref(), &mut found);
        Some((
            imp.diagnosis_page.title().to_string(),
            found,
            imp.diagnosis_retry_button.is_visible(),
        ))
    }
    /// The retry button of the page that explains a partition that cannot be
    /// browsed (shown only for errors that can change).
    pub fn diagnosis_retry_button(&self) -> gtk::Button {
        self.active_content()
            .imp()
            .diagnosis_retry_button
            .get()
            .clone()
    }
    /// The "Copy details" button of the same page.
    pub fn diagnosis_copy_button(&self) -> gtk::Button {
        self.active_content()
            .imp()
            .diagnosis_copy_button
            .get()
            .clone()
    }
    /// The plain-text report of the diagnosis the page shows, if it does.
    pub fn diagnosis_report(&self) -> Option<String> {
        self.active_content()
            .imp()
            .diagnosis
            .borrow()
            .as_ref()
            .map(|diagnosis| diagnosis.report())
    }
    pub fn navigation(&self) -> &gtk::Box {
        &self.imp().navigation
    }
    pub fn set_space_info(&self, info: &str) {
        self.active_content().imp().space_label.set_label(info);
    }
    #[cfg(test)]
    pub(crate) fn space_info(&self) -> String {
        self.active_content().imp().space_label.label().to_string()
    }
    pub fn rendering(&self) -> bool {
        self.active_content().imp().rendering.get()
    }
    pub fn set_show_parent(&self, show: bool) {
        self.imp().show_parent.set(show);
        if !self.imp().panel_host.get() {
            return;
        }
        let view = &self.imp().tab_view;
        let pages = view.pages();
        for index in 0..pages.n_items() {
            if let Some(page) = pages.item(index).and_downcast::<adw::TabPage>()
                && let Ok(content) = page.child().downcast::<Self>()
            {
                content.imp().show_parent.set(show);
            }
        }
    }
    pub fn show_parent(&self) -> bool {
        self.imp().show_parent.get()
    }

    pub fn selected_entry(&self) -> Option<Arc<lcmd_core::Entry>> {
        self.active_content()
            .imp()
            .selection
            .get()
            .unwrap()
            .selected_item()
            .and_downcast::<EntryObject>()
            .and_then(|item| item.entry())
    }
    pub fn entries(&self) -> Vec<Arc<lcmd_core::Entry>> {
        let model = self.active_content().imp().model.get().unwrap().clone();
        (0..model.n_items())
            .filter_map(|index| {
                model
                    .item(index)
                    .and_downcast::<EntryObject>()
                    .and_then(|object| object.entry())
            })
            .collect()
    }

    pub fn set_active(&self, active: bool) {
        if active {
            self.add_css_class("active");
            self.remove_css_class("inactive");
        } else {
            self.remove_css_class("active");
            self.add_css_class("inactive");
        }
    }

    /// The page of the content stack and the title of the loading page.
    #[cfg(test)]
    pub fn test_page(&self) -> (String, String) {
        let imp = self.active_content();
        let imp = imp.imp();
        (
            imp.content_stack
                .visible_child_name()
                .map(|name| name.to_string())
                .unwrap_or_default(),
            imp.loading_page.title().to_string(),
        )
    }

    /// The counter text of the loading page, if it is shown.
    #[cfg(test)]
    pub fn test_loading_progress(&self) -> Option<String> {
        let imp = self.active_content();
        let imp = imp.imp();
        imp.loading_progress
            .is_visible()
            .then(|| imp.loading_progress.label().to_string())
    }

    /// Forgets the read the loading page waits for, so that its pending delay
    /// timer and the progress polling do nothing: the read has finished with an
    /// error or a diagnosis, which stay visible.
    pub(super) fn end_loading_page(&self) {
        let imp = self.imp();
        imp.loading_key.set(None);
        imp.loading_shown.set(false);
    }

    /// Says on the loading page that the read is still waiting.
    pub(super) fn show_waiting(&self, tab: &TabState) {
        let imp = self.imp();
        imp.loading_waiting.set_visible(tab.waiting);
        if !tab.waiting {
            return;
        }
        let text = crate::window::waiting_text(&tab.location);
        if imp.loading_waiting.label() != text {
            imp.loading_waiting.set_label(&text);
            crate::a11y::announce(&*imp.status_label, &text);
        }
    }

    /// Puts up the loading page when the read `key` is still the one running.
    pub(super) fn show_loading_page(&self, key: (u64, u64), title: &str) {
        let imp = self.imp();
        if imp.loading_key.get() != Some(key) || imp.loading_shown.get() {
            return;
        }
        imp.loading_shown.set(true);
        imp.loading_page.set_title(title);
        imp.loading_progress.set_visible(false);
        let had_focus = imp
            .list_slot
            .state_flags()
            .contains(gtk::StateFlags::FOCUS_WITHIN);
        imp.content_stack.set_visible_child_name("loading");
        if had_focus {
            // Keep the focus (and the keys) in the panel.
            imp.loading_cancel_button.grab_focus();
        }
        let place = imp.loading_page.description().unwrap_or_default();
        crate::a11y::announce(&*imp.status_label, &format!("{title} {place}"));
    }

    /// Shows how many entries the read of tab `tab_id`, generation `generation`
    /// has found so far (polled by the window while it runs).
    pub fn set_loading_progress(&self, tab_id: u64, generation: u64, found: u64) {
        let panel = self.active_content();
        let imp = panel.imp();
        if imp.loading_key.get() != Some((tab_id, generation)) || found == 0 {
            return;
        }
        imp.loading_progress.set_visible(true);
        imp.loading_progress.set_label(
            &ngettext("{count} item found", "{count} items found", found)
                .fill(&[("count", &found)]),
        );
    }

    /// Shows the comment of the cursor item after the status text (a cursor
    /// move does not re-render the panel).
    pub fn update_cursor_comment(&self, tab: &TabState) {
        let active = self.active_content();
        let imp = active.imp();
        let base = imp.status_base.borrow();
        if base.is_empty() {
            return;
        }
        let mut status = base.clone();
        drop(base);
        let comment = cursor_comment(tab);
        if let Some(comment) = &comment {
            status.push_str(" · ");
            status.push_str(&lcmd_core::comments::one_line(comment));
        }
        if imp.status_label.label() != status {
            imp.status_label.set_label(&status);
            imp.status_label.set_tooltip_text(
                (imp.status_has_tip.get() || comment.is_some()).then_some(status.as_str()),
            );
        }
    }
}
