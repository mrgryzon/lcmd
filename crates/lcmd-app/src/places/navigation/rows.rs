use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::Side;

use super::{current_mounts, info_row, path_label, row};
use crate::i18n::{Fill, gettext};
use crate::places::mounts::MountClass;
use crate::window::LcmdWindow;

#[cfg(not(windows))]
use lcmd_core::Location;

/// Prefix of a Places row's widget name, which carries the row's location
/// (path or URI) so that it is known whatever text the row shows.
pub(super) const LOCATION_PREFIX: &str = "place:";

/// One Places entry, on a single line: icon, the name, and the location (a path
/// or URI, home written as `~`) dim and right-aligned, middle-ellipsized when
/// the popup is narrow. The full location is the tooltip. The row is the
/// list's focus stop; the caller connects `activate`.
pub(crate) fn place_row(icon: &str, name: &str, location: &str) -> gtk::ListBoxRow {
    let icon = gtk::Image::from_icon_name(icon);
    icon.add_css_class("dim-label");
    let name = crate::network::ssh_alias::shown(name);
    let name = name.as_str();
    let title = gtk::Label::new(Some(name));
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    // Short names are never ellipsized: the location gives way first.
    title.set_width_chars(i32::try_from(name.chars().count().clamp(1, 28)).unwrap_or(28));
    title.add_css_class("place-name");
    let detail = gtk::Label::new(Some(&shown_location(location)));
    detail.set_xalign(1.0);
    detail.set_hexpand(true);
    detail.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    detail.add_css_class("dim-label");
    detail.add_css_class("caption");
    detail.add_css_class("place-detail");
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.append(&icon);
    content.append(&title);
    content.append(&detail);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row.set_widget_name(&format!("{LOCATION_PREFIX}{location}"));
    row.set_tooltip_text(Some(&crate::network::ssh_alias::shown(location)));
    // GTK puts a tooltip at the pointer, over the rows below: none where it
    // would only repeat what the row shows.
    row.connect_query_tooltip(|row, _, _, _, _| {
        if tooltip_repeats_row(row) {
            row.stop_signal_emission_by_name("query-tooltip");
        }
        false
    });
    select_on_focus(&row);
    activate_on_click(&row);
    row
}

/// Whether the tooltip of `row` says no more than its labels: the location
/// the row shows (the home folder written out or not), with nothing cut off.
pub(crate) fn tooltip_repeats_row(row: &gtk::ListBoxRow) -> bool {
    let (Some(tooltip), Some(name), Some(detail)) = (
        row.tooltip_text(),
        row_label(row, "place-name"),
        row_label(row, "place-detail"),
    ) else {
        return false;
    };
    !name.layout().is_ellipsized()
        && !detail.layout().is_ellipsized()
        && (tooltip == detail.text() || shown_location(&tooltip) == detail.text())
}

/// A location as shown in a row: the home folder is written `~`.
pub(super) fn shown_location(location: &str) -> String {
    let path = Path::new(location);
    match path.strip_prefix(glib::home_dir()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) if path.is_absolute() => {
            format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display())
        }
        // The real host of a location with a key file, not its alias.
        _ => crate::network::ssh_alias::shown(location),
    }
}

/// The location (path or URI) a Places row stands for; empty for headings.
pub(crate) fn row_location(row: &gtk::ListBoxRow) -> String {
    row.widget_name()
        .strip_prefix(LOCATION_PREFIX)
        .unwrap_or_default()
        .to_owned()
}

/// The label with `class` inside a Places row.
pub(super) fn row_label(row: &gtk::ListBoxRow, class: &str) -> Option<gtk::Label> {
    let mut stack = vec![row.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = stack.pop() {
        if let Ok(label) = widget.clone().downcast::<gtk::Label>()
            && label.has_css_class(class)
        {
            return Some(label);
        }
        let mut child = widget.last_child();
        while let Some(current) = child {
            child = current.prev_sibling();
            stack.push(current);
        }
    }
    None
}

/// Makes a left click on the row do what Enter does.
///
/// A list box reports a click as its own `row-activated` signal, but the rows
/// of the Places menu act on the row's `activate` signal (the one Enter
/// emits), so a click alone did nothing. Buttons inside a row (eject,
/// unmount) claim their own clicks and never reach this gesture. The popup
/// closes on the first click, so the second click of a double click lands
/// outside the row and does not activate it again.
pub(super) fn activate_on_click(row: &gtk::ListBoxRow) {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_PRIMARY);
    let weak = row.downgrade();
    click.connect_released(move |gesture, presses, x, y| {
        let Some(row) = weak.upgrade() else { return };
        let inside =
            x >= 0.0 && y >= 0.0 && x < f64::from(row.width()) && y < f64::from(row.height());
        if presses == 1 && inside && row.is_activatable() && row.is_sensitive() {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            row.emit_by_name::<()>("activate", &[]);
        }
    });
    row.add_controller(click);
}

/// Makes the row that has keyboard focus the list's selected row, so the
/// list shows one highlighted row, drawn like the panels' cursor row (the
/// toolkit's `:selected` look), instead of a separate selection and focus
/// ring that can disagree.
pub(super) fn select_on_focus(row: &gtk::ListBoxRow) {
    let focus = gtk::EventControllerFocus::new();
    let weak = row.downgrade();
    focus.connect_enter(move |_| {
        if let Some(row) = weak.upgrade()
            && let Some(list) = row.parent().and_downcast::<gtk::ListBox>()
            && !row.is_selected()
        {
            list.select_row(Some(&row));
        }
    });
    row.add_controller(focus);
}

/// Name of the marker widget showing that a Places row is the panel's
/// location (see [`mark_current_places`]).
pub(super) const CURRENT_MARKER: &str = "places-current-marker";

/// Marks the Places rows that match the folder `side` shows: a check mark at
/// the end of the row for an entry that is that folder, and, only when there
/// is none, a dim one on the deepest entry(ies) that contain it. The marker
/// has the tooltip and accessible description "Current location" (or
/// "Contains the current location"). Safe to call again (as rows arrive).
/// Returns the first marked row (the folder itself, else the deepest entry
/// containing it), if any.
pub(crate) fn mark_current_places(
    list: &gtk::ListBox,
    window: &LcmdWindow,
    side: Side,
) -> Option<gtk::ListBoxRow> {
    // Not on Windows: resolving a path on a network drive whose server is
    // gone blocks the main thread for 20 seconds or more.
    #[cfg(not(windows))]
    let currents = {
        let mut currents = vec![window.location(side)];
        if let Location::Local(path) = &currents[0]
            && let Ok(real) = std::fs::canonicalize(path)
            && real != *path
        {
            currents.push(Location::Local(real));
        }
        currents
    };
    #[cfg(windows)]
    let currents = [window.location(side)];
    let mut rows = Vec::new();
    let mut child = list.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(row) = widget.downcast::<gtk::ListBoxRow>() {
            rows.push(row);
        }
    }
    let places = rows
        .iter()
        .map(|row| {
            if row.has_css_class("places-add") {
                return None;
            }
            lcmd_core::places::to_location(&row_location(row))
        })
        .collect::<Vec<_>>();
    let markers = lcmd_core::places::place_markers(&places, &currents);
    // The markers are only the exact entries or, when there are none, the
    // deepest containing ones: the first marked row is the one to focus.
    let to_focus = rows
        .iter()
        .zip(&markers)
        .find(|(_, marker)| marker.is_some())
        .map(|(row, _)| row.clone());
    for (row, marker) in rows.iter().zip(markers) {
        let Some(content) = row.child().and_downcast::<gtk::Box>() else {
            continue;
        };
        let existing = {
            let mut found = None;
            let mut child = content.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if widget.widget_name() == CURRENT_MARKER {
                    found = Some(widget);
                }
            }
            found
        };
        if let Some(existing) = existing {
            content.remove(&existing);
            row.remove_css_class("place-current");
            row.remove_css_class("place-contains-current");
        }
        let Some(marker) = marker else { continue };
        let (class, text) = match marker {
            lcmd_core::places::PlaceMatch::Exact => ("place-current", gettext("Current location")),
            lcmd_core::places::PlaceMatch::Inside(_) => (
                "place-contains-current",
                gettext("Contains the current location"),
            ),
        };
        let text = text.as_str();
        let image = gtk::Image::from_icon_name("object-select-symbolic");
        image.set_widget_name(CURRENT_MARKER);
        image.add_css_class("place-marker");
        image.set_valign(gtk::Align::Center);
        image.set_tooltip_text(Some(text));
        image.update_property(&[gtk::accessible::Property::Description(text)]);
        // The last item, after any mount or bookmark buttons, so the markers
        // line up at the row's end.
        content.append(&image);
        row.add_css_class(class);
        row.update_property(&[gtk::accessible::Property::Description(text)]);
    }
    to_focus
}

/// A dim, small, middle-ellipsized line of text (a path or URI).
pub(crate) fn caption_label(text: &str) -> gtk::Label {
    let label = path_label(&crate::network::ssh_alias::shown(text));
    label.add_css_class("dim-label");
    label.add_css_class("caption");
    label
}

/// Sets the dim text at the end of a row built by [`place_row`].
pub(super) fn set_detail(row: &gtk::ListBoxRow, text: &str) {
    if let Some(label) = row_label(row, "place-detail") {
        label.set_text(text);
    }
}

/// Removes the dim text at the end of a row (the location stays the tooltip).
pub(crate) fn clear_detail(row: &gtk::ListBoxRow) {
    set_detail(row, "");
}

/// Shows a drive that did not answer (a network drive whose server is gone):
/// dimmed like a missing bookmark, with the reason in a tooltip.
pub(super) fn mark_unavailable(row: &gtk::ListBoxRow, path: &Path) {
    row.add_css_class("bookmark-missing");
    set_detail(row, &gettext("Not available"));
    // Translators: {location} is the address of a drive or bookmark.
    row.set_tooltip_text(Some(
        &gettext("Not available: {location}").fill(&[("location", &path.display().to_string())]),
    ));
}

/// Rows of mounts whose free space is filled in once it has been read.
/// The flag is true for a medium that cannot be written (disc, read-only image).
pub(crate) type SpaceRows = Rc<RefCell<Vec<(gtk::ListBoxRow, PathBuf, bool)>>>;

/// A compact section heading row for the Places list.
pub(crate) fn heading_row(text: &str) -> gtk::ListBoxRow {
    let heading = gtk::Label::new(Some(text));
    heading.set_xalign(0.0);
    heading.add_css_class("caption-heading");
    heading.add_css_class("dim-label");
    heading.add_css_class("place-heading");
    heading.update_property(&[gtk::accessible::Property::Label(text)]);
    info_row(&heading)
}

/// Appends the listed mounts of one class (see [`crate::places::mounts`]), under a
/// heading if given and if there are any. Free space is read later, off the
/// main thread.
pub(crate) fn append_mount_rows(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
    class: MountClass,
    spaces: &SpaceRows,
    heading: Option<&str>,
) {
    let mounts = current_mounts()
        .into_iter()
        .filter(|(mount_class, _)| *mount_class == class)
        .collect::<Vec<_>>();
    // Volumes that are not mounted yet are listed with the devices.
    let volumes = if class == MountClass::Device {
        crate::places::drives::unmounted_volumes()
    } else {
        Vec::new()
    };
    if mounts.is_empty() && volumes.is_empty() {
        return;
    }
    if let Some(heading) = heading {
        list.append(&heading_row(heading));
    }
    for (_, entry) in &mounts {
        let path = entry.mount_point.clone();
        let row = row(
            &crate::places::mounts::display_name(entry),
            crate::places::mounts::icon_name(class, entry.kind),
            path.clone(),
            window,
            side,
            popover,
        );
        crate::places::drives::add_row_buttons(window, &row, &path, popover);
        list.append(&row);
        if entry.available {
            // The free space arrives later: keep room for it.
            set_detail(&row, "");
            if let Some(label) = row_label(&row, "place-detail") {
                label.set_width_chars(13);
            }
            let read_only = entry.kind == lcmd_core::platform::VolumeKind::Optical
                || matches!(
                    entry.fs_type.as_str(),
                    "iso9660" | "udf" | "squashfs" | "erofs" | "cdfs"
                );
            spaces.borrow_mut().push((row, path, read_only));
        } else {
            mark_unavailable(&row, &path);
        }
    }
    for volume in &volumes {
        list.append(&volume_row(volume, window, side, popover));
    }
}

/// A volume that is not mounted: activating it mounts and opens it.
pub(super) fn volume_row(
    volume: &crate::places::drives::UnmountedVolume,
    window: &LcmdWindow,
    side: Side,
    popover: &gtk::Popover,
) -> gtk::ListBoxRow {
    let row = place_row("drive-removable-media-symbolic", &volume.name, "");
    set_detail(&row, &gettext("Not mounted"));
    row.set_tooltip_text(Some(
        // Translators: tooltip of a drive in the Places menu that is not mounted yet.
        &gettext("Mount {name} and show it").fill(&[("name", &volume.name)]),
    ));
    if let Some(icon) = &volume.icon
        && let Some(image) = row
            .child()
            .and_downcast::<gtk::Box>()
            .and_then(|content| content.first_child())
            .and_downcast::<gtk::Image>()
    {
        crate::appearance::kept_icons::show(&image, icon);
    }
    let (weak_window, weak_popover) = (window.downgrade(), popover.downgrade());
    let volume = volume.clone();
    row.connect_activate(move |_| {
        if let Some(popover) = weak_popover.upgrade() {
            popover.popdown();
        }
        if let Some(window) = weak_window.upgrade() {
            crate::places::drives::mount_volume(&window, side, &volume);
        }
    });
    row
}

/// Makes the keyboard focus ring visible in the popup's window.
///
/// GTK shows focus rings only after keyboard interaction and hides them again
/// on every pointer press. A popup opened with a mouse click (and one whose
/// key presses go to a popover surface, which does not update the window's
/// state) would show no focus at all although a row has it, so the ring is
/// switched on whenever a popup takes focus or receives a key.
///
/// The window property alone is not enough: the `focus-visible` state of the
/// widget that has focus is derived from it only when focus moves, and GTK
/// can clear it on the widget (an input event from the pointer that the popup
/// opened under) without the window noticing, which hid the ring on the
/// "Connect to server..." button after Tab in about one run in seven. So the
/// state is also set on the focus widget itself; call this after moving focus.
pub(crate) fn show_focus_ring(widget: &impl IsA<gtk::Widget>) {
    if let Some(window) = widget.root().and_downcast::<gtk::Window>() {
        if !window.gets_focus_visible() {
            window.set_focus_visible(true);
        }
        if let Some(focus) = gtk::prelude::GtkWindowExt::focus(&window)
            && !focus.has_visible_focus()
        {
            focus.set_state_flags(gtk::StateFlags::FOCUS_VISIBLE, false);
        }
    }
}

/// True when `widget` is `ancestor` or inside it.
pub(super) fn is_within(widget: &gtk::Widget, ancestor: &impl IsA<gtk::Widget>) -> bool {
    widget == ancestor.upcast_ref() || widget.is_ancestor(ancestor)
}

/// The name and the dim text at the end of a Places row.
pub(crate) fn row_labels(row: &gtk::ListBoxRow) -> (String, String) {
    let text = |class| {
        row_label(row, class)
            .map(|label| label.text().to_string())
            .unwrap_or_default()
    };
    (text("place-name"), text("place-detail"))
}

/// The rows of the list that can take focus, top to bottom.
pub(super) fn focusable_rows(list: &gtk::ListBox) -> Vec<gtk::ListBoxRow> {
    let mut rows = Vec::new();
    let mut child = list.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(row) = widget.downcast::<gtk::ListBoxRow>()
            && row.is_focusable()
            && row.is_sensitive()
            && row.is_visible()
        {
            rows.push(row);
        }
    }
    rows
}
