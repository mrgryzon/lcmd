//! Integration with the desktop environment that must not assume GNOME.

use std::sync::Once;

/// Resource path of the symbolic icons bundled with the application.
pub(super) const ICON_RESOURCE_PATH: &str = "/io/github/mrgryzon/lcmd/icons";

/// Makes the bundled symbolic icons a fallback of the icon theme: icon themes
/// of other desktops (Breeze on KDE) lack some of the names the interface
/// uses. A theme that has an icon keeps priority. Safe to call repeatedly;
/// needs a display.
pub fn register_icon_fallback() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_resource_path(ICON_RESOURCE_PATH);
        }
    });
}
