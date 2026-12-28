//! Icon themes and accent colour chosen independently of the desktop.
//!
//! File and folder icons come from a dedicated [`gtk::IconTheme`] when the
//! user picks a theme for them (or overrides the interface icon theme, so
//! that "Follow system" for files still means the system's theme): a
//! `GtkImage` cannot take a theme of its own, so the icon is looked up there
//! and shown as a paintable. Icons the chosen theme lacks come from the
//! display theme as before. The interface icon theme is the `gtk-icon-theme-name`
//! setting of the display; the system's value is remembered when it is first
//! overridden and put back on "Follow system".
//!
//! While the property is overridden, `GtkSettings` does not show a change of
//! the desktop's theme: the display reports it, and what falls back on the
//! desktop's theme (file icons, the icons a skin lacks) follows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use glib::prelude::*;
use gtk::prelude::*;
use lcmd_core::AppearanceConfig;
use lcmd_core::icon_themes::{IconThemeInfo, ThemeUse, discover};
use libadwaita as adw;

use crate::panel::shell_icons::{self, Lookup, ShellKey, Wanted};

/// Resource path of the bundled symbolic icons (see `desktop.rs`).
const ICON_RESOURCE_PATH: &str = "/io/github/mrgryzon/lcmd/icons";

#[derive(Default)]
struct State {
    /// The dedicated theme for file icons, when one is in use.
    theme: Option<gtk::IconTheme>,
    /// Its name; `None` while file icons come from the display's theme.
    name: Option<String>,
    /// Icon size of rows that do not set a pixel size.
    size: i32,
    /// The system's `gtk-icon-theme-name` before the first override.
    system_interface: Option<String>,
    /// Whether `gtk-icon-theme-name` is overridden (`system_interface` valid).
    interface_overridden: bool,
    /// Whether the desktop's changes of its icon theme are watched.
    watching_desktop: bool,
    /// Images showing a file icon, to redo them when the theme changes.
    images: HashMap<usize, ShownIcon>,
    /// Windows only: show the shell's icons (`appearance.windows_file_icons`).
    shell_icons: bool,
    /// Images (by pointer) waiting for the shell icon of a key.
    waiting: HashMap<ShellKey, Vec<usize>>,
    /// Breeze drawings made for a scale factor ([`breeze_drawing`]), by file,
    /// size and scale: one is shown in many rows. `None` until the display's
    /// icon theme is watched for them.
    drawings: Option<Drawings>,
    accent: Option<gtk::CssProvider>,
    accent_name: String,
}

type Drawings = HashMap<(PathBuf, i32, i32), gtk::IconPaintable>;

/// An image that shows a file icon.
struct ShownIcon {
    image: glib::WeakRef<gtk::Image>,
    /// The theme icon (also the placeholder until the shell icon arrives).
    icon: gio::Icon,
    /// What the shell's icon depends on, when shell icons apply to the image.
    shell: Option<ShellKey>,
    /// The shell icon put into the image by us.
    shell_shown: Option<gtk::gdk::Paintable>,
}

/// What [`show`] put into an image.
enum Shown {
    /// The shell's icon.
    Shell(gtk::gdk::Paintable),
    /// A theme icon; the shell's icon has been asked for and is on its way.
    Waiting,
    /// A theme icon.
    Theme,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { size: 24, ..State::default() });
}

/// Shows a file or folder icon in `image`, from the chosen file icon theme.
pub(crate) fn set_file_icon(image: &gtk::Image, icon: &gio::Icon) {
    set_icon(image, icon, None);
}

/// Like [`set_file_icon`] for the icon of `entry`: with the Windows file icons
/// setting on, the shell's icon of the entry replaces `icon` (shown until it
/// has been fetched).
pub(crate) fn set_entry_icon(image: &gtk::Image, icon: &gio::Icon, entry: &lcmd_core::Entry) {
    // The key is kept even while the setting is off, so that switching it on
    // reaches the rows already shown.
    let shell = shell_icons::available().then(|| ShellKey::of(entry));
    set_icon(image, icon, shell);
}

fn set_icon(image: &gtk::Image, icon: &gio::Icon, shell: Option<ShellKey>) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        if state.images.len() > 4096 {
            state
                .images
                .retain(|_, shown| shown.image.upgrade().is_some());
            // Images still alive keep waiting for their shell icon.
            let State {
                images, waiting, ..
            } = &mut *state;
            waiting.retain(|_, ids| {
                ids.retain(|id| images.contains_key(id));
                !ids.is_empty()
            });
        }
        let mut shown = ShownIcon {
            image: image.downgrade(),
            icon: icon.clone(),
            shell,
            shell_shown: None,
        };
        let id = image.as_ptr() as usize;
        watch_images(&mut state, image);
        match show(&mut state, image, &shown) {
            Shown::Shell(paintable) => shown.shell_shown = Some(paintable),
            Shown::Waiting => {
                if let Some(key) = &shown.shell {
                    state.waiting.entry(key.clone()).or_default().push(id);
                }
            }
            Shown::Theme => {}
        }
        state.images.insert(id, shown);
    });
}

/// Puts the icon into `image`.
fn show(state: &mut State, image: &gtk::Image, shown: &ShownIcon) -> Shown {
    let size = if image.pixel_size() > 0 {
        image.pixel_size()
    } else {
        state.size
    };
    let mut waiting = false;
    if state.shell_icons
        && let Some(key) = &shown.shell
    {
        match shell_icons::lookup(key, size, image.scale_factor()) {
            Lookup::Ready(paintable) => {
                image.set_paintable(Some(&paintable));
                return Shown::Shell(paintable);
            }
            Lookup::Pending => waiting = true,
            Lookup::Missing => {}
        }
    }
    let icon = &match &state.theme {
        Some(theme) if theme.theme_name().starts_with("lcmd-skin-") => {
            most_specific(theme, &shown.icon)
        }
        _ => shown.icon.clone(),
    };
    if let Some(paintable) = scaled_drawing(state, image, icon, size) {
        image.set_paintable(Some(&paintable));
    } else if let Some(theme) = &state.theme
        && icon.is::<gio::ThemedIcon>()
        && theme.has_gicon(icon)
    {
        let paintable = theme.lookup_by_gicon(
            icon,
            size,
            image.scale_factor().max(1),
            image.direction(),
            gtk::IconLookupFlags::empty(),
        );
        image.set_paintable(Some(&paintable));
    } else {
        crate::appearance::kept_icons::keep(icon, size);
        image.set_from_gicon(icon);
    }
    if waiting {
        Shown::Waiting
    } else {
        Shown::Theme
    }
}

/// The [`breeze_drawing`] for `image`, when the theme of the file icons is
/// Breeze and the image is drawn scaled.
fn scaled_drawing(
    state: &mut State,
    image: &gtk::Image,
    icon: &gio::Icon,
    size: i32,
) -> Option<gtk::IconPaintable> {
    let scale = image.scale_factor();
    if scale <= 1 || !icon.is::<gio::ThemedIcon>() {
        return None;
    }
    let display = gtk::IconTheme::for_display(&image.display());
    let theme = state
        .theme
        .as_ref()
        .filter(|theme| theme.has_gicon(icon))
        .unwrap_or(&display);
    if !is_breeze(&theme.theme_name()) || !theme.has_gicon(icon) {
        return None;
    }
    crate::appearance::kept_icons::keep(icon, size);
    let file = breeze_drawing(theme, icon, size, image.direction())?;
    let key = (file.path()?, size, scale);
    Some(
        state
            .drawings
            .get_or_insert_default()
            .entry(key)
            .or_insert_with(|| gtk::IconPaintable::for_file(&file, size, scale))
            .clone(),
    )
}

fn is_breeze(theme: &str) -> bool {
    theme.to_ascii_lowercase().starts_with("breeze")
}

/// The file Breeze draws `icon` with at `size` on an unscaled screen. Breeze
/// draws its small folders in one colour, and on a scaled screen GTK takes the
/// folder of 16 pixels three times over (48 pixels, just the size wanted) for
/// one of 24, so the drawing is chosen as if unscaled and then rendered at the
/// scale. A symbolic icon has one drawing: GTK colours it itself.
pub(crate) fn breeze_drawing(
    theme: &gtk::IconTheme,
    icon: &gio::Icon,
    size: i32,
    direction: gtk::TextDirection,
) -> Option<gio::File> {
    let drawing = theme.lookup_by_gicon(icon, size, 1, direction, gtk::IconLookupFlags::empty());
    if drawing.is_symbolic() {
        return None;
    }
    drawing.file()
}

/// Draws the icon of `image` again when the scale of its screen changes, and
/// those of all images when the desktop's icon theme does: GTK follows both by
/// itself only for the icons it looks up.
fn watch_images(state: &mut State, image: &gtk::Image) {
    const WATCHED: &str = "lcmd-scaled-icon";
    if !image.has_css_class(WATCHED) {
        image.add_css_class(WATCHED);
        image.connect_scale_factor_notify(rescale);
    }
    if state.drawings.is_none() {
        state.drawings = Some(Drawings::new());
        gtk::IconTheme::for_display(&image.display()).connect_changed(|_| {
            // In an idle turn: the change may come while an icon is put up.
            glib::idle_add_local_once(|| {
                STATE.with(|state| redraw_all(&mut state.borrow_mut()));
            });
        });
    }
}

/// Puts the icon of `image` in again for its new scale factor.
fn rescale(image: &gtk::Image) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let id = image.as_ptr() as usize;
        let mut images = std::mem::take(&mut state.images);
        if let Some(shown) = images.get_mut(&id)
            && shows_our_icon(image, shown)
        {
            redraw(&mut state, image, id, shown);
        }
        state.images = images;
    });
}

/// Puts the icon of `image` in again, after what decides it has changed.
fn redraw(state: &mut State, image: &gtk::Image, id: usize, shown: &mut ShownIcon) {
    shown.shell_shown = match show(state, image, shown) {
        Shown::Shell(paintable) => Some(paintable),
        Shown::Waiting => {
            if let Some(key) = &shown.shell {
                state.waiting.entry(key.clone()).or_default().push(id);
            }
            None
        }
        Shown::Theme => None,
    };
}

/// [`redraw`] for every image there still is.
fn redraw_all(state: &mut State) {
    if let Some(drawings) = &mut state.drawings {
        drawings.clear();
    }
    state.waiting.clear();
    let images = std::mem::take(&mut state.images);
    let mut kept = HashMap::new();
    for (id, mut shown) in images {
        let Some(image) = shown.image.upgrade() else {
            continue;
        };
        // A thumbnail or other picture in the same image stays.
        if shows_our_icon(&image, &shown) {
            redraw(state, &image, id, &mut shown);
        }
        kept.insert(id, shown);
    }
    state.images = kept;
}

/// Whether `image` still shows what [`show`] put there (a theme icon or our
/// shell icon), not a thumbnail or other picture put in later.
fn shows_our_icon(image: &gtk::Image, shown: &ShownIcon) -> bool {
    image.storage_type() != gtk::ImageType::Paintable
        || image.paintable().is_some_and(|paintable| {
            paintable.is::<gtk::IconPaintable>() || shown.shell_shown.as_ref() == Some(&paintable)
        })
}

/// A shell icon for `key` has been fetched: the images waiting for it show it.
pub(crate) fn shell_icon_arrived(key: &ShellKey) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(waiting) = state.waiting.remove(key) else {
            return;
        };
        let mut images = std::mem::take(&mut state.images);
        for id in waiting {
            let Some(shown) = images.get_mut(&id) else {
                continue;
            };
            if shown.shell.as_ref() != Some(key) {
                continue;
            }
            let Some(image) = shown.image.upgrade() else {
                continue;
            };
            if !shows_our_icon(&image, shown) {
                continue;
            }
            match show(&mut state, &image, shown) {
                Shown::Shell(paintable) => shown.shell_shown = Some(paintable),
                // The same entry at another size, still on its way.
                Shown::Waiting => state.waiting.entry(key.clone()).or_default().push(id),
                Shown::Theme => {}
            }
        }
        state.images = images;
    });
}

/// The first name of `icon` that `theme` or a theme it inherits has, alone.
/// GTK asks each theme for every name before the theme it inherits, so a skin's
/// generic icon (`text-x-generic`) would stand for every type the skin lacks.
fn most_specific(theme: &gtk::IconTheme, icon: &gio::Icon) -> gio::Icon {
    icon.downcast_ref::<gio::ThemedIcon>()
        .and_then(|themed| themed.names().into_iter().find(|name| theme.has_icon(name)))
        .map_or_else(|| icon.clone(), |name| gio::ThemedIcon::new(&name).upcast())
}

/// Whether an image still waits for the shell icon of `key`, and is on screen.
pub(crate) fn shell_icon_wanted(key: &ShellKey) -> Wanted {
    STATE.with(|state| {
        let state = state.borrow();
        let mut wanted = Wanted::No;
        for id in state.waiting.get(key).into_iter().flatten() {
            let Some(shown) = state.images.get(id) else {
                continue;
            };
            if shown.shell.as_ref() != Some(key) {
                continue;
            }
            let Some(image) = shown.image.upgrade() else {
                continue;
            };
            if image.is_mapped() {
                return Wanted::Shown;
            }
            wanted = Wanted::Kept;
        }
        wanted
    })
}

/// The shell icon for `key` will not be fetched: no image waits for it.
pub(crate) fn shell_icon_given_up(key: &ShellKey) {
    STATE.with(|state| {
        state.borrow_mut().waiting.remove(key);
    });
}

/// Applies the icon theme and accent settings (at start and live).
pub(crate) fn apply_settings(appearance: &AppearanceConfig) {
    apply_interface_theme(&appearance.interface_icon_theme);
    apply_file_theme(
        &appearance.file_icon_theme,
        appearance.icon_size,
        appearance.windows_file_icons,
    );
    apply_accent(&appearance.accent_color);
}

/// Sets `gtk-icon-theme-name`; empty goes back to following the system.
fn apply_interface_theme(theme: &str) {
    let Some(settings) = gtk::Settings::default() else {
        return;
    };
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        if theme.is_empty() {
            if state.interface_overridden {
                state.interface_overridden = false;
                state.system_interface = None;
                // Setting the old name again would stay the application's
                // value: later changes of the desktop's theme would be lost.
                settings.reset_property("gtk-icon-theme-name");
            }
        } else {
            if !std::mem::replace(&mut state.watching_desktop, true)
                && let Some(display) = gtk::gdk::Display::default()
            {
                display.connect_setting_changed(|_, name| {
                    if name == "gtk-icon-theme-name" {
                        // Read in an idle turn: GTK may still be handling the
                        // change, and reading it sets the property.
                        glib::idle_add_local_once(|| {
                            if let Some(theme) =
                                gtk::Settings::default().and_then(|s| desktop_icon_theme(&s))
                            {
                                desktop_theme_changed(&theme);
                            }
                        });
                    }
                });
            }
            if !state.interface_overridden {
                state.interface_overridden = true;
                state.system_interface =
                    settings.gtk_icon_theme_name().map(|name| name.to_string());
            }
            if settings.gtk_icon_theme_name().as_deref() != Some(theme) {
                settings.set_gtk_icon_theme_name(Some(theme));
            }
        }
    });
}

/// The desktop's icon theme while the property overrides it: what the property
/// says without the override, which is then put back. (`gdk_display_get_setting`
/// cannot be asked: the binding hands it a value of no type, which GTK refuses.)
pub(crate) fn desktop_icon_theme(settings: &gtk::Settings) -> Option<String> {
    let shown = settings.gtk_icon_theme_name();
    settings.reset_property("gtk-icon-theme-name");
    let desktop = settings.gtk_icon_theme_name().map(Into::into);
    settings.set_gtk_icon_theme_name(shown.as_deref());
    desktop
}

/// The desktop's icon theme is `theme` now. Under an override, what falls
/// back on it is redone.
pub(crate) fn desktop_theme_changed(theme: &str) {
    let changed = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let changed =
            state.interface_overridden && state.system_interface.as_deref() != Some(theme);
        if changed {
            state.system_interface = Some(theme.to_owned());
        }
        changed
    });
    if changed {
        crate::appearance::skins::desktop_theme_changed();
    }
}

/// Selects the dedicated file icon theme (`""` follows the system) and redoes
/// every icon on screen.
fn apply_file_theme(theme: &str, icon_size: u32, shell_icons: bool) {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.size = i32::try_from(icon_size.clamp(16, 48)).unwrap_or(24);
        state.shell_icons = shell_icons::available() && shell_icons;
        shell_icons::clear();
        let name = if theme.is_empty() {
            // Follow the system: only a separate instance when the interface
            // theme override would otherwise change the file icons too.
            state.system_interface.clone()
        } else {
            Some(theme.to_owned())
        };
        if let Some(name) = &name {
            let instance = gtk::IconTheme::new();
            let path = search_path_of(&display);
            let path = path.iter().map(PathBuf::as_path).collect::<Vec<_>>();
            instance.set_search_path(&path);
            instance.add_resource_path(ICON_RESOURCE_PATH);
            instance.set_theme_name(Some(name));
            state.theme = Some(instance);
        } else {
            state.theme = None;
        }
        state.name = name;
        redraw_all(&mut state);
    });
}

fn search_path_of(display: &gtk::gdk::Display) -> Vec<PathBuf> {
    gtk::IconTheme::for_display(display).search_path()
}

/// The search path without the folders the program wrote itself.
fn installed_path(display: &gtk::gdk::Display) -> Vec<PathBuf> {
    crate::appearance::installed_icon_path(search_path_of(display))
}

/// The desktop's icon theme, whatever overrides it.
pub(crate) fn system_theme() -> String {
    STATE.with(|state| {
        let state = state.borrow();
        let system = if state.interface_overridden {
            state.system_interface.clone()
        } else {
            gtk::Settings::default()
                .and_then(|settings| settings.gtk_icon_theme_name())
                .map(Into::into)
        };
        system.unwrap_or_else(|| "Adwaita".to_owned())
    })
}

#[cfg(test)]
/// The name of the dedicated file icon theme in use; `None` when file icons
/// come from the display's theme.
pub(crate) fn file_theme_name() -> Option<String> {
    STATE.with(|state| state.borrow().name.clone())
}

/// Whether an icon theme of that name is installed, whatever icons it has.
pub(crate) fn is_installed(name: &str) -> bool {
    gtk::gdk::Display::default().is_some_and(|display| {
        lcmd_core::icon_themes::is_installed(&installed_path(&display), name)
    })
}

/// The installed themes to choose from, by display name.
pub(crate) fn installed_themes(usage: ThemeUse) -> Vec<IconThemeInfo> {
    let Some(display) = gtk::gdk::Display::default() else {
        return Vec::new();
    };
    discover(&installed_path(&display), usage)
}

/// The libadwaita accent of a settings value.
pub(crate) fn accent_of(name: &str) -> Option<adw::AccentColor> {
    Some(match name {
        "blue" => adw::AccentColor::Blue,
        "teal" => adw::AccentColor::Teal,
        "green" => adw::AccentColor::Green,
        "yellow" => adw::AccentColor::Yellow,
        "orange" => adw::AccentColor::Orange,
        "red" => adw::AccentColor::Red,
        "pink" => adw::AccentColor::Pink,
        "purple" => adw::AccentColor::Purple,
        "slate" => adw::AccentColor::Slate,
        _ => return None,
    })
}

/// Overrides the accent colour; `system` (or an unknown name) leaves the
/// desktop's accent. libadwaita has no setter for the accent of an
/// application, so the colours its `AdwAccentColor` API gives are put into the
/// named colours the style sheet uses (the way libadwaita itself applies the
/// system accent).
fn apply_accent(name: &str) {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let style = adw::StyleManager::default();
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        if let Some(old) = state.accent.take() {
            gtk::style_context_remove_provider_for_display(&display, &old);
        }
        name.clone_into(&mut state.accent_name);
        let Some(accent) = accent_of(name) else {
            return;
        };
        let background = accent.to_rgba();
        let text =
            crate::appearance::skins::readable_accent(accent.to_standalone_rgba(style.is_dark()));
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&format!(
            "@define-color accent_bg_color {background};\n@define-color accent_color {text};\n"
        ));
        // Above libadwaita's own accent provider, which uses the application
        // priority.
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            crate::appearance::skins::priority(gtk::STYLE_PROVIDER_PRIORITY_USER),
        );
        state.accent = Some(provider);
    });
}

/// Re-applies the accent after the light/dark style changed (the text colour
/// differs between the two).
pub(crate) fn accent_style_changed() {
    let name = STATE.with(|state| state.borrow().accent_name.clone());
    apply_accent(&name);
}

/// The accent colour name in force (`system` when not overridden).
#[cfg(test)]
pub(crate) fn active_accent() -> Option<String> {
    STATE.with(|state| {
        let state = state.borrow();
        state.accent.as_ref().map(|_| state.accent_name.clone())
    })
}
