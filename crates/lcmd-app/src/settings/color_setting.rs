//! The colour row of Preferences: a hex/CSS entry and a colour picker button
//! kept in sync. Typing a colour and pressing Enter (or the apply button) saves
//! it; picking one in the dialog saves it at once. Text that is not a colour
//! shows the error style and is never saved.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::gettext;
use crate::window::LcmdWindow;

/// Formats a colour as `#rrggbb`, or `#rrggbbaa` when it is not opaque.
pub(crate) fn to_hex(color: &gtk::gdk::RGBA) -> String {
    let channel = |value: f32| -> u8 {
        // Clamped to 0..=255 first, so the conversion cannot truncate or wrap.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        byte
    };
    let (red, green, blue) = (
        channel(color.red()),
        channel(color.green()),
        channel(color.blue()),
    );
    let alpha = channel(color.alpha());
    if alpha == 255 {
        format!("#{red:02x}{green:02x}{blue:02x}")
    } else {
        format!("#{red:02x}{green:02x}{blue:02x}{alpha:02x}")
    }
}

/// Builds the row for the setting `key` (current value `value`); `save` is
/// called with the new colour text whenever a valid colour is committed.
pub(crate) fn color_row(
    window: &LcmdWindow,
    title: &str,
    subtitle: &str,
    value: &str,
    save: impl Fn(&str) + 'static,
) -> adw::EntryRow {
    let row = adw::EntryRow::builder()
        .title(title)
        .text(value)
        .show_apply_button(true)
        .build();
    row.set_tooltip_text(Some(subtitle).filter(|text| !text.is_empty()));
    let dialog = gtk::ColorDialog::builder()
        .title(title)
        .with_alpha(true)
        .modal(true)
        .build();
    let button = gtk::ColorDialogButton::builder()
        .dialog(&dialog)
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("Choose a color"))
        .build();
    if let Ok(rgba) = gtk::gdk::RGBA::parse(value) {
        button.set_rgba(&rgba);
    }
    button.update_property(&[gtk::accessible::Property::Label(&gettext("Choose a color"))]);
    row.add_suffix(&button);

    // Set while one control updates the other, so the two do not echo.
    let syncing = Rc::new(Cell::new(false));
    let save = Rc::new(save);

    {
        let syncing = syncing.clone();
        let button = button.clone();
        row.connect_changed(move |row| {
            if syncing.get() {
                return;
            }
            let text = row.text();
            match gtk::gdk::RGBA::parse(text.as_str().trim()) {
                Ok(rgba) => {
                    row.remove_css_class("error");
                    syncing.set(true);
                    button.set_rgba(&rgba);
                    syncing.set(false);
                }
                Err(_) => row.add_css_class("error"),
            }
        });
    }
    {
        let weak = window.downgrade();
        let save = save.clone();
        row.connect_apply(move |row| {
            let text = row.text();
            if gtk::gdk::RGBA::parse(text.as_str().trim()).is_err() {
                row.add_css_class("error");
                if let Some(window) = weak.upgrade() {
                    window.show_setting_error(&gettext(
                        "Not a valid color. Use a hex value such as #3584e4.",
                    ));
                }
                return;
            }
            row.remove_css_class("error");
            save(text.as_str().trim());
        });
    }
    {
        let syncing = syncing.clone();
        // Weak: the button is in the row.
        let row = row.downgrade();
        let save = save.clone();
        button.connect_rgba_notify(move |button| {
            let Some(row) = row.upgrade().filter(|_| !syncing.get()) else {
                return;
            };
            let hex = to_hex(&button.rgba());
            syncing.set(true);
            row.set_text(&hex);
            syncing.set(false);
            row.remove_css_class("error");
            save(&hex);
        });
    }
    row
}
