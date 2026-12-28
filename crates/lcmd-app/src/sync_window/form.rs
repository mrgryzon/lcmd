//! The options of the Synchronize window: reading them out of the widgets,
//! and the removable chips of those that differ from the default.

use std::rc::Rc;

use adw::prelude::*;
use lcmd_core::{CompareBy, Mask, SyncOptions};
use libadwaita as adw;

use super::widget;
use crate::i18n::{Fill, gettext};

/// The default date tolerance, in seconds.
const TOLERANCE: &str = "2";
/// The index of "Date and size" in the "Compare by" list.
const BY_DATE: u32 = 2;

/// The options in the widgets; on a mistake, the row it is in and why.
pub(super) fn read(builder: &gtk::Builder) -> Result<SyncOptions, (&'static str, String)> {
    let tolerance = widget::<adw::EntryRow>(builder, "tolerance")
        .text()
        .trim()
        .parse::<u64>()
        .map_err(|_| {
            (
                "tolerance",
                gettext("Date tolerance must be a non-negative integer."),
            )
        })?;
    let mask = widget::<adw::EntryRow>(builder, "mask").text();
    let masks = if mask.is_empty() {
        None
    } else {
        Some(Mask::parse(&mask).map_err(|error| ("mask", error.to_string()))?)
    };
    let by = match widget::<adw::ComboRow>(builder, "compare_by").selected() {
        0 => CompareBy::Name,
        1 => CompareBy::Size,
        3 => CompareBy::Content,
        _ => CompareBy::Date,
    };
    let active = |id| widget::<adw::SwitchRow>(builder, id).is_active();
    Ok(SyncOptions {
        recursive: active("recursive"),
        by,
        ignore_dst_diff_seconds: tolerance,
        ignore_hidden: active("hidden"),
        masks,
        follow_links: active("follow_links"),
        ..SyncOptions::default()
    })
}

/// Marks the row with a mistake (and unmarks the others).
pub(super) fn show_error(builder: &gtk::Builder, field: Option<&str>) {
    for id in ["tolerance", "mask"] {
        let row = widget::<gtk::Widget>(builder, id);
        if field == Some(id) {
            row.add_css_class("error");
        } else {
            row.remove_css_class("error");
        }
    }
}

/// One option that is not at its default.
#[derive(Clone, Copy)]
enum Changed {
    By,
    Tolerance,
    Mask,
    Recursive,
    Hidden,
    FollowLinks,
}

fn changed(builder: &gtk::Builder) -> Vec<(Changed, String)> {
    let mut found = Vec::new();
    let by = widget::<adw::ComboRow>(builder, "compare_by");
    if by.selected() != BY_DATE
        && let Some(item) = by.selected_item().and_downcast::<gtk::StringObject>()
    {
        found.push((
            Changed::By,
            // Translators: a chip under the folders; {what} is "Name", "Size" or "Content".
            gettext("Compare by: {what}").fill(&[("what", &item.string())]),
        ));
    }
    let tolerance = widget::<adw::EntryRow>(builder, "tolerance").text();
    if tolerance != TOLERANCE {
        found.push((
            Changed::Tolerance,
            // Translators: a chip under the folders; {seconds} is a number.
            gettext("Date tolerance: {seconds} s").fill(&[("seconds", &tolerance)]),
        ));
    }
    let mask = widget::<adw::EntryRow>(builder, "mask").text();
    if !mask.is_empty() {
        found.push((
            Changed::Mask,
            // Translators: a chip under the folders; {mask} is a name pattern such as "*.txt".
            gettext("Mask: {mask}").fill(&[("mask", &mask)]),
        ));
    }
    let active = |id| widget::<adw::SwitchRow>(builder, id).is_active();
    if !active("recursive") {
        found.push((Changed::Recursive, gettext("Not recursive")));
    }
    if active("hidden") {
        found.push((Changed::Hidden, gettext("Hidden files ignored")));
    }
    if active("follow_links") {
        found.push((Changed::FollowLinks, gettext("Links followed")));
    }
    found
}

fn reset(builder: &gtk::Builder, option: Changed) {
    let switch = |id, value| widget::<adw::SwitchRow>(builder, id).set_active(value);
    match option {
        Changed::By => widget::<adw::ComboRow>(builder, "compare_by").set_selected(BY_DATE),
        Changed::Tolerance => widget::<adw::EntryRow>(builder, "tolerance").set_text(TOLERANCE),
        Changed::Mask => widget::<adw::EntryRow>(builder, "mask").set_text(""),
        Changed::Recursive => switch("recursive", true),
        Changed::Hidden => switch("hidden", false),
        Changed::FollowLinks => switch("follow_links", false),
    }
}

/// Shows the options that are set as removable chips beside the Options button.
pub(super) fn refresh_chips(builder: &gtk::Builder) {
    let area: adw::WrapBox = widget(builder, "chips");
    while let Some(child) = area.first_child() {
        area.remove(&child);
    }
    for (option, text) in changed(builder) {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        content.add_css_class("search-chip");
        let label = gtk::Label::new(Some(&text));
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(30);
        content.append(&label);
        let remove = gtk::Button::from_icon_name("window-close-symbolic");
        remove.add_css_class("flat");
        remove.add_css_class("circular");
        remove.set_tooltip_text(Some(&gettext("Reset this option")));
        remove.update_property(&[gtk::accessible::Property::Label(
            // Translators: the name of a button; {option} is what it resets,
            // for example "Not recursive".
            &gettext("Reset option {option}").fill(&[("option", &text)]),
        )]);
        let weak = builder.downgrade();
        remove.connect_clicked(move |_| {
            if let Some(builder) = weak.upgrade() {
                // The chip (and the button) goes: the focus moves on first.
                widget::<gtk::Widget>(&builder, "options_button").grab_focus();
                reset(&builder, option);
            }
        });
        content.append(&remove);
        area.append(&content);
    }
}

/// Connects `changed` to every option.
pub(super) fn on_any_change(builder: &gtk::Builder, changed: &Rc<dyn Fn()>) {
    for id in ["tolerance", "mask"] {
        let changed = changed.clone();
        widget::<adw::EntryRow>(builder, id).connect_changed(move |_| changed());
    }
    for id in ["recursive", "hidden", "follow_links"] {
        let changed = changed.clone();
        widget::<adw::SwitchRow>(builder, id).connect_active_notify(move |_| changed());
    }
    let changed = changed.clone();
    widget::<adw::ComboRow>(builder, "compare_by").connect_selected_notify(move |_| changed());
}
