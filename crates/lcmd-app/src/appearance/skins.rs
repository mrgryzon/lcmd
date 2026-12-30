//! Applying the skin chosen in Preferences (`appearance.skin`): its style
//! sheets, its colours for the terminal, and the live reload when a file of
//! the skin is saved. The skin itself is read by `lcmd_core::appearance::skin`.
//!
//! The order of the style providers when a skin changes the look, above the
//! user's `gtk.css` (which may set colours): the sheet generated from the
//! skin, its `skin.css`, the rules that show a state (`state.css`; with a
//! `skin.css` also `skin_guard.css`), and the user's own settings. With plain
//! Adwaita none of the first two exist and the others keep their usual
//! priorities, so nothing differs from a program without skins.
//!
//! "Follow desktop" (and a skin based on it) also watches the files the look
//! of the desktop is read from (`lcmd_core::appearance::skin::desktop`). What
//! has no files (Windows) is read again when a window becomes active or
//! libadwaita's style changes.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::AppearanceConfig;
use lcmd_core::appearance::skin::{
    self, Builtin, Color, DesktopLook, Loaded, Mode, Resources, Skin, Sources, Surroundings,
    css::{BUTTON_FOCUS_RULES, FILE_LIST_CLASS, picture_rules, restyles, style_sheet},
    desktop::{Desktop, Environment, Look, Watched},
    palette::{Accent, Palette, derive},
};
use lcmd_core::fonts::{FontSpec, GENERIC_FAMILIES};
use libadwaita as adw;

use crate::appearance::cover_picture::{self, Slot};
use crate::appearance::{skin_icons, skin_pictures, theming};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

const GENERATED: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
const CUSTOM: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 2;
const STATE_RULES: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 3;
pub(crate) const OVERRIDE: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 4;

/// Waited after the last change of a skin's files before reading them again.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// What the loaded skin was loaded from.
#[derive(Clone, Default, PartialEq)]
struct Source {
    choice: String,
    folder: PathBuf,
}

#[derive(Default)]
struct Current {
    source: Option<Source>,
    accent: String,
    mark: String,
    loaded: Rc<Loaded>,
    /// The color of marked names that reads on the picture of the lists.
    picture_mark: Option<Color>,
    /// The icon themes made of the skin's `icons/`.
    icons: Option<skin_icons::Themes>,
    /// The providers of the skin (generated, then `skin.css`).
    providers: Vec<gtk::CssProvider>,
    /// `state.css`, and `skin_guard.css` while there is a `skin.css`.
    state_rules: Vec<gtk::CssProvider>,
    /// Whether the skin changes the style (the other priorities are raised).
    styled: bool,
    messages: Vec<String>,
    monitors: Vec<gio::FileMonitor>,
    /// What the monitors watch.
    watched: Vec<Watch>,
    reload: Option<glib::SourceId>,
    windows: Vec<glib::WeakRef<LcmdWindow>>,
    hooked: bool,
    /// The problems of the skin that no window has been told of, as the skin
    /// was loaded before the first one.
    untold: bool,
}

/// Called after the style changed, until it returns false.
type Listener = Box<dyn Fn() -> bool>;

/// A folder to watch and what of it matters.
#[derive(Clone, Debug, PartialEq)]
struct Watch {
    folder: PathBuf,
    /// The changes of the desktop's files; empty for a folder of the skin,
    /// where every change counts.
    files: Vec<Watched>,
    /// The only entry of the folder that matters.
    only: Option<PathBuf>,
}

/// The desktop's look, with what this system cannot show left out.
struct InstalledLook(Environment);

impl DesktopLook for InstalledLook {
    fn look(&self) -> Look {
        let mut look = self.0.look();
        // High contrast is libadwaita's look, with nothing of Windows'.
        if look.source == Some(Desktop::Windows) && surroundings().high_contrast {
            look.skin = None;
            look.icons = None;
            look.source = None;
        }
        if let Some(skin) = &mut look.skin {
            keep_installed(skin);
        }
        look
    }
}

/// The names of the installed font families, in lower case.
fn installed_families() -> Vec<String> {
    // At a start this is the first widget, ahead of `kept_icons::install`:
    // a label looks up no icons, so it leaves the icon cache alone.
    gtk::Label::new(None)
        .pango_context()
        .list_families()
        .iter()
        .map(|family| family.name().to_lowercase())
        .collect()
}

/// Removes the fonts and icon themes that are not installed here (the
/// shell's bundled fonts, or the host's in the Flatpak): a missing monospace
/// font would fall back to a proportional one.
fn keep_installed(skin: &mut Skin) {
    let families = installed_families();
    let fonts = &mut skin.fonts;
    for font in [
        &mut fonts.file_list,
        &mut fonts.viewer,
        &mut fonts.terminal,
        &mut fonts.interface,
    ] {
        let installed = |spec: &FontSpec| {
            families.contains(&spec.family.to_lowercase())
                || GENERIC_FAMILIES
                    .iter()
                    .any(|generic| generic.eq_ignore_ascii_case(&spec.family))
        };
        if font.as_ref().is_some_and(|spec| !installed(spec)) {
            *font = None;
        }
    }
    for theme in [&mut skin.icon_themes.files, &mut skin.icon_themes.interface] {
        if theme
            .as_ref()
            .is_some_and(|name| !crate::appearance::theming::is_installed(name))
        {
            *theme = None;
        }
    }
}

#[cfg(test)]
thread_local! {
    static ENVIRONMENT: RefCell<Option<Environment>> = const { RefCell::new(None) };
}

/// Makes the desktop's look come from `environment`, not from the process's.
#[cfg(test)]
pub(crate) fn use_environment(environment: Environment) {
    ENVIRONMENT.with(|slot| *slot.borrow_mut() = Some(environment));
}

fn environment() -> Environment {
    #[cfg(test)]
    if let Some(environment) = ENVIRONMENT.with(|slot| slot.borrow().clone()) {
        return environment;
    }
    let environment = Environment::from_process();
    // A test never reads the registry of the machine it runs on, whose accent
    // and Windows version would decide what it sees.
    #[cfg(test)]
    let environment = Environment {
        registry: None,
        ..environment
    };
    environment
}

/// The desktop whose look is in the skin in use.
pub(crate) fn followed() -> Option<Desktop> {
    CURRENT.with(|current| current.borrow().loaded.desktop)
}

thread_local! {
    static CURRENT: RefCell<Current> = RefCell::default();
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
}

/// Calls `listener` after each change of the skin, until it returns false. For
/// what reads named colours once instead of following the style sheet.
pub(crate) fn on_change(listener: impl Fn() -> bool + 'static) {
    LISTENERS.with(|listeners| listeners.borrow_mut().push(Box::new(listener)));
}

fn notify_listeners() {
    glib::idle_add_local_once(|| {
        let mut running = LISTENERS.with(RefCell::take);
        running.retain(|listener| listener());
        LISTENERS.with(|listeners| {
            let mut added = listeners.borrow_mut();
            running.append(&mut added);
            *added = running;
        });
    });
}

fn surroundings() -> Surroundings {
    let style = adw::StyleManager::default();
    Surroundings {
        dark: style.is_dark(),
        high_contrast: style.is_high_contrast(),
    }
}

/// The appearance in force: `chosen` with every "From the skin" resolved.
pub(crate) fn effective(chosen: &AppearanceConfig) -> AppearanceConfig {
    let (loaded, icons, picture_mark) = CURRENT.with(|current| {
        let current = current.borrow();
        (
            current.loaded.clone(),
            current.icons.clone(),
            current.picture_mark,
        )
    });
    let mut result = skin::effective(chosen, &loaded.skin, surroundings());
    if let Some(mark) = picture_mark
        && chosen.mark_color == lcmd_core::FROM_SKIN
    {
        result.mark_color = mark.to_string();
    }
    // The skin's own icons, over the theme it names.
    if let Some(icons) = icons {
        // Icons of the interface only (those of Windows) do not show up
        // beside an interface theme the user chose, as the ".." row would.
        if chosen.file_icon_theme == lcmd_core::FROM_SKIN
            && (chosen.interface_icon_theme == lcmd_core::FROM_SKIN
                || !loaded.icons.is_symbolic_only())
        {
            result.file_icon_theme = icons.files;
        }
        if chosen.interface_icon_theme == lcmd_core::FROM_SKIN {
            result.interface_icon_theme = icons.interface;
        }
    }
    result
}

/// The files of the built-in skins, in the program's resources.
pub(crate) struct Embedded;

impl Resources for Embedded {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE)
            .ok()
            .map(|data| data.to_vec())
    }

    fn entries(&self, path: &str) -> Vec<String> {
        gio::resources_enumerate_children(path, gio::ResourceLookupFlags::NONE)
            .map(|names| names.iter().map(ToString::to_string).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_BUILTINS: std::cell::Cell<&'static [Builtin]> =
        const { std::cell::Cell::new(skin::BUILTINS) };
}

/// Makes `builtins` the built-in skins.
#[cfg(test)]
pub(crate) fn use_builtins(builtins: &'static [Builtin]) {
    TEST_BUILTINS.set(builtins);
}

/// The skins that are part of the program.
pub(crate) fn builtins() -> &'static [Builtin] {
    #[cfg(test)]
    return TEST_BUILTINS.get();
    #[cfg(not(test))]
    skin::BUILTINS
}

/// The priority of a style provider of the user's settings, which has to win
/// over the skin; `usual` while there is no skin to win over.
pub(crate) fn priority(usual: u32) -> u32 {
    if CURRENT.with(|current| current.borrow().styled) {
        OVERRIDE
    } else {
        usual
    }
}

/// What is wrong with the skin in use.
pub(crate) fn messages() -> Vec<String> {
    CURRENT.with(|current| current.borrow().messages.clone())
}

/// The `skins` folder beside the configuration of `window`.
pub(crate) fn folder(window: &LcmdWindow) -> PathBuf {
    folder_in(window.config_dir().as_deref())
}

/// The `skins` folder beside the configuration in `dir`.
pub(crate) fn folder_in(dir: Option<&Path>) -> PathBuf {
    dir.map(|dir| dir.join(skin::FOLDER)).unwrap_or_default()
}

/// Loads and applies the skin, the icon themes and light or dark of
/// `appearance` before the first window has any widget with an icon, so that
/// what it is built of takes them as it is made: set afterwards, GTK reads the
/// icon theme again and styles everything anew, several times over. `folder`
/// is the [`folder`] of the windows. Only the first call does anything, and
/// says so; [`update`] then finds it all in place.
pub(crate) fn prepare(appearance: &AppearanceConfig, folder: PathBuf) -> bool {
    let first = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        if current.source.is_some() {
            return false;
        }
        current.source = Some(Source {
            choice: appearance.skin.clone(),
            folder,
        });
        current.accent.clone_from(&appearance.accent_color);
        current.mark.clone_from(&appearance.mark_color);
        true
    });
    if !first {
        return false;
    }
    read();
    // Before the style is followed and the sheets are made: their colours
    // depend on it.
    set_color_scheme(&effective(appearance).theme);
    hook_style();
    install();
    crate::appearance::theming::apply_settings(&effective(appearance));
    true
}

/// Asks libadwaita for the light or dark of the setting `theme`.
pub(crate) fn set_color_scheme(theme: &str) {
    let scheme = match theme {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        // What a desktop's look says when the system does not.
        "prefer-light" => adw::ColorScheme::PreferLight,
        "prefer-dark" => adw::ColorScheme::PreferDark,
        _ => adw::ColorScheme::Default,
    };
    adw::StyleManager::default().set_color_scheme(scheme);
}

/// Loads and applies the skin of the configuration of `window`, when it is not
/// the one in use already. Returns whether anything changed.
pub(crate) fn update(window: &LcmdWindow) -> bool {
    let config = window.config_snapshot().appearance;
    let source = Source {
        choice: config.skin.clone(),
        folder: folder(window),
    };
    hook_style();
    hook_application(window);
    let (load, restyle) = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        if !current
            .windows
            .iter()
            .any(|known| known.upgrade().as_ref() == Some(window))
        {
            current.windows.retain(|known| known.upgrade().is_some());
            current.windows.push(window.downgrade());
        }
        let load = current.source.as_ref() != Some(&source);
        let restyle = load
            || current.accent != config.accent_color
            // Pictures are veiled by what marked names need.
            || (current.mark != config.mark_color && !current.loaded.pictures.is_empty());
        current.accent.clone_from(&config.accent_color);
        current.mark.clone_from(&config.mark_color);
        current.source = Some(source);
        (load, restyle)
    });
    if load {
        read();
    }
    if restyle {
        install();
    }
    if CURRENT.with(|current| std::mem::take(&mut current.borrow_mut().untold)) {
        report_problems(window);
    }
    restyle
}

fn report_problems(window: &LcmdWindow) {
    window.notify(crate::window::notice::Notice::new(gettext(
        "The skin has problems; see Preferences, Appearance.",
    )));
}

/// Reads the skin's files again and watches them.
fn read() {
    let Some(source) = CURRENT.with(|current| current.borrow().source.clone()) else {
        return;
    };
    let mut loaded = skin::load(
        &source.choice,
        Sources {
            folder: &source.folder,
            builtins: builtins(),
            desktop: &InstalledLook(environment()),
            resources: &Embedded,
        },
    );
    if cfg!(windows) {
        let families = installed_families();
        loaded
            .skin
            .fonts
            .use_windows_monospace(|name| families.contains(&name.to_lowercase()));
    }
    let watched = watches(&source, &loaded);
    let replaced = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        current.loaded = Rc::new(loaded);
        // Monitors that stay miss nothing between the reading and now.
        if current.watched == watched {
            return false;
        }
        let monitors = watched.iter().filter_map(monitor).collect();
        for old in std::mem::replace(&mut current.monitors, monitors) {
            old.cancel();
        }
        !std::mem::replace(&mut current.watched, watched).is_empty()
    });
    // What changed before a new monitor was there is read once more.
    if replaced {
        schedule_reload();
    }
}

/// What to watch: the folders of a custom skin and the `skins` folder, so that
/// a skin that is saved, removed or created is seen, and the desktop's files.
fn watches(source: &Source, loaded: &Loaded) -> Vec<Watch> {
    if source.choice == skin::ADWAITA {
        return Vec::new();
    }
    let mut watches: Vec<Watch> = Vec::new();
    if source.choice != skin::DESKTOP {
        // While there is no `skins` folder, its parent tells when it appears.
        let root = if source.folder.is_dir() {
            Some((source.folder.clone(), None))
        } else {
            source
                .folder
                .parent()
                .map(|parent| (parent.to_path_buf(), Some(source.folder.clone())))
        };
        let folders = loaded.watch.iter().map(|folder| (folder.clone(), None));
        for (folder, only) in root.into_iter().chain(folders) {
            if !watches.iter().any(|known| known.folder == folder) {
                watches.push(Watch {
                    folder,
                    files: Vec::new(),
                    only,
                });
            }
        }
    }
    for watched in &loaded.desktop_watch {
        let mut files = vec![watched.clone()];
        // A file that is a symbolic link changes where it points.
        if let Watched::File(file) = watched
            && file.is_symlink()
            && let Ok(target) = file.canonicalize()
        {
            files.push(Watched::File(target));
        }
        for watched in files {
            let folder = match &watched {
                Watched::File(file) => file.parent(),
                Watched::Sockets(folder) => Some(folder.as_path()),
                Watched::Activation => None,
            };
            // The nearest folder that is there; GIO would poll for one that
            // is not.
            let Some(folder) = folder.and_then(|folder| folder.ancestors().find(|a| a.is_dir()))
            else {
                continue;
            };
            match watches
                .iter_mut()
                .find(|known| known.folder == folder && !known.files.is_empty())
            {
                Some(known) => {
                    if !known.files.contains(&watched) {
                        known.files.push(watched);
                    }
                }
                None => watches.push(Watch {
                    folder: folder.to_path_buf(),
                    files: vec![watched],
                    only: None,
                }),
            }
        }
    }
    watches
}

fn monitor(watch: &Watch) -> Option<gio::FileMonitor> {
    let monitor = gio::File::for_path(&watch.folder)
        .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        .ok()?;
    let Watch { files, only, .. } = watch.clone();
    monitor.connect_changed(move |_, file, other, event| {
        if event == gio::FileMonitorEvent::AttributeChanged {
            return;
        }
        let mut paths = [Some(file), other]
            .into_iter()
            .flatten()
            .filter_map(gio::prelude::FileExt::path);
        let matters = paths.any(|path| {
            only.as_ref().is_none_or(|only| *only == path)
                && (files.is_empty() || files.iter().any(|watched| watched.concerns(&path)))
        });
        if matters {
            schedule_reload();
        }
    });
    Some(monitor)
}

fn schedule_reload() {
    let source = glib::timeout_add_local_once(DEBOUNCE, || {
        CURRENT.with(|current| current.borrow_mut().reload = None);
        reload();
    });
    if let Some(earlier) = CURRENT.with(|current| current.borrow_mut().reload.replace(source)) {
        earlier.remove();
    }
}

/// The folder of the skin in use was exchanged (replaced): watches the new one
/// and reads it.
pub(crate) fn reread() {
    CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        for old in current.monitors.drain(..) {
            old.cancel();
        }
        current.watched.clear();
    });
    reload();
}

/// The desktop's icon theme changed under an override: the icon themes of a
/// skin fall back on it, and are written anew.
pub(crate) fn desktop_theme_changed() {
    install();
    for window in windows() {
        window.apply_appearance();
    }
}

/// Reads the skin in use again and applies it in every window.
fn reload() {
    let before = CURRENT.with(|current| current.borrow().loaded.clone());
    read();
    // Pictures named by `skin.css` may have changed with the same text.
    let after = CURRENT.with(|current| current.borrow().loaded.clone());
    if before == after && after.style_sheets.iter().all(|css| !css.contains("url(")) {
        return;
    }
    install();
    for window in windows() {
        window.apply_appearance();
    }
}

fn windows() -> Vec<LcmdWindow> {
    CURRENT.with(|current| {
        current
            .borrow()
            .windows
            .iter()
            .filter_map(glib::WeakRef::upgrade)
            .collect()
    })
}

/// Follows light and dark, high contrast and the system's accent.
fn hook_style() {
    if CURRENT.with(|current| std::mem::replace(&mut current.borrow_mut().hooked, true)) {
        return;
    }
    let style = adw::StyleManager::default();
    style.connect_dark_notify(|_| {
        refresh_desktop();
        install();
        crate::appearance::theming::accent_style_changed();
        for window in windows() {
            window.apply_mark_appearance();
        }
    });
    style.connect_high_contrast_notify(|_| {
        refresh_desktop();
        install();
        for window in windows() {
            window.apply_appearance();
        }
    });
    style.connect_accent_color_rgba_notify(|_| {
        if !refresh_desktop() {
            install();
        }
    });
}

/// Reads a desktop's look that has no files to watch again, and applies it
/// when it differs. Returns whether it did.
fn refresh_desktop() -> bool {
    let before = CURRENT.with(|current| current.borrow().loaded.clone());
    if !before.desktop_watch.contains(&Watched::Activation) {
        return false;
    }
    read();
    if CURRENT.with(|current| current.borrow().loaded == before) {
        return false;
    }
    install();
    for window in windows() {
        window.apply_appearance();
    }
    true
}

fn refresh_when_active(window: &gtk::Window) {
    window.connect_is_active_notify(|window| {
        if window.is_active() {
            glib::idle_add_local_once(|| {
                refresh_desktop();
            });
        }
    });
}

/// Removes the written icons when the program ends, and watches which of its
/// windows is active.
fn hook_application(window: &LcmdWindow) {
    thread_local! {
        static HOOKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if let Some(app) = window.application()
        && !HOOKED.replace(true)
    {
        app.connect_shutdown(|_| {
            skin_icons::remove();
            crate::appearance::icon_aliases::remove();
        });
        app.windows().iter().for_each(refresh_when_active);
        app.connect_window_added(|_, window| refresh_when_active(window));
    }
}

/// The color of marked names with `chosen` as the setting.
fn mark_color(loaded: &Loaded, chosen: &str, mode: Mode, accent: Color) -> Color {
    let own = if chosen == lcmd_core::FROM_SKIN {
        loaded.skin.mark_color(mode)
    } else {
        Color::parse(chosen)
    };
    own.unwrap_or(accent)
}

/// The accent as accented text, with `chosen` as the setting.
fn accent_text(palette: &Palette, chosen: &str, mode: Mode) -> Color {
    let dark = mode == Mode::Dark;
    let style = adw::StyleManager::default();
    let other = theming::accent_of(chosen).map(|accent| accent.to_standalone_rgba(dark));
    other
        .map(core_color)
        .or_else(|| palette.get("accent_color"))
        .unwrap_or_else(|| core_color(style.accent_color().to_standalone_rgba(dark)))
}

fn add_provider(css: &str, priority: u32) -> gtk::CssProvider {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(css);
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, priority);
    }
    provider
}

fn resource_provider(name: &str, priority: u32) -> gtk::CssProvider {
    let provider = gtk::CssProvider::new();
    provider.load_from_resource(&format!("/io/github/mrgryzon/lcmd/{name}"));
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, priority);
    }
    provider
}

fn core_color(color: gtk::gdk::RGBA) -> Color {
    Color::parse(&crate::settings::color_setting::to_hex(&color)).unwrap_or(Color::BLACK)
}

/// The accent the user or the system chose, as accented text.
fn other_accent(chosen: &str) -> Accent {
    let system = chosen == lcmd_core::FROM_SKIN || chosen == "system";
    let style = adw::StyleManager::default();
    Accent::Other {
        // A named accent is applied (and adjusted) by `theming`.
        text: system.then(|| core_color(style.accent_color().to_standalone_rgba(style.is_dark()))),
    }
}

fn has_accent(skin: &Skin, mode: Mode) -> bool {
    skin.accent.is_some() || skin.colors(mode).contains_key("accent")
}

/// The colours of the skin in `mode`, none under high contrast.
fn palette(skin: &Skin, chosen: &str, mode: Mode, high_contrast: bool) -> Palette {
    if high_contrast {
        return Palette::default();
    }
    let accent = if chosen == lcmd_core::FROM_SKIN && has_accent(skin, mode) {
        Accent::Skin
    } else {
        other_accent(chosen)
    };
    derive(skin, mode, accent)
}

/// `color` adjusted to be readable on the backgrounds of the skin, for an
/// accent chosen over it.
pub(crate) fn readable_accent(color: gtk::gdk::RGBA) -> gtk::gdk::RGBA {
    let (loaded, around) = (
        CURRENT.with(|current| current.borrow().loaded.clone()),
        surroundings(),
    );
    if around.high_contrast {
        return color;
    }
    let palette = derive(
        &loaded.skin,
        Mode::of(around.dark),
        Accent::Other { text: None },
    );
    let Some(backgrounds) = palette.text_backgrounds() else {
        return color;
    };
    gtk::gdk::RGBA::parse(core_color(color).readable_on(&backgrounds).to_string()).unwrap_or(color)
}

/// The pictures styled for `shown`. Both modes are styled, so that the
/// messages do not depend on the mode.
fn style_pictures(
    loaded: &Loaded,
    chosen: &str,
    mark: &str,
    shown: Mode,
    messages: &mut Vec<String>,
) -> skin_pictures::Styled {
    let style = |mode| {
        let palette = palette(&loaded.skin, chosen, mode, false);
        let accent = accent_text(&palette, chosen, mode);
        let skin_accent = has_accent(&loaded.skin, mode)
            .then(|| derive(&loaded.skin, mode, Accent::Skin).get("accent_color"))
            .flatten();
        skin_pictures::pictures(
            loaded,
            &skin_pictures::Colors {
                mode,
                palette: &palette,
                mark: mark_color(loaded, mark, mode, accent),
                mark_chosen: mark != lcmd_core::FROM_SKIN && !mark.is_empty(),
                accent,
                skin_accent,
            },
        )
    };
    let mut light = style(Mode::Light);
    let mut dark = style(Mode::Dark);
    messages.append(&mut light.messages);
    messages.append(&mut dark.messages);
    match shown {
        Mode::Light => light,
        Mode::Dark => dark,
    }
}

/// Loads the `skin.css` files; the second value collects their errors.
fn sheet_providers(
    display: &gtk::gdk::Display,
    sheets: &[String],
) -> (Vec<gtk::CssProvider>, Rc<RefCell<Vec<String>>>) {
    let problems = Rc::new(RefCell::new(Vec::new()));
    let mut providers = Vec::new();
    for css in sheets {
        let provider = gtk::CssProvider::new();
        let found = problems.clone();
        provider.connect_parsing_error(move |_, section, error| {
            // Translators: {line} is a line number of a skin's style sheet,
            // {error} what is wrong there.
            found
                .borrow_mut()
                .push(gettext("skin.css, line {line}: {error}").fill(&[
                    ("line", &(section.start_location().lines() + 1)),
                    ("error", &error.message()),
                ]));
        });
        provider.load_from_string(css);
        gtk::style_context_add_provider_for_display(display, &provider, CUSTOM);
        providers.push(provider);
    }
    (providers, problems)
}

/// Everything the author should know, each message once.
fn all_messages(
    loaded: &Loaded,
    chosen: &str,
    pictures: Vec<String>,
    sheets: Vec<String>,
) -> Vec<String> {
    let mut messages = loaded.messages.clone();
    let palettes = [Mode::Light, Mode::Dark]
        .into_iter()
        .flat_map(|mode| palette(&loaded.skin, chosen, mode, false).messages);
    for message in palettes.chain(pictures) {
        if !messages.contains(&message) {
            messages.push(message);
        }
    }
    messages.extend(sheets);
    messages
}

/// What of the pictures of a skin is not a matter of the style sheet.
#[derive(Default)]
struct Shown {
    /// The color of marked names that reads on the picture of the lists.
    mark: Option<Color>,
    /// Whether buttons have pictures.
    buttons: bool,
    /// The `cover` pictures the program draws itself.
    window_cover: Option<cover_picture::Cover>,
    list_cover: Option<cover_picture::Cover>,
}

/// Adds the rules of the pictures to `css`, leaving out the `cover` pictures
/// the program draws itself.
fn add_pictures(css: &mut String, styled: skin_pictures::Styled, sheets: &[String]) -> Shown {
    let skin_pictures::Styled {
        mut pictures,
        mut window_cover,
        mut list_cover,
        mark,
        ..
    } = styled;
    // A `skin.css` with rules of its own for the window or the lists has to
    // win over the picture, which it only can over one in the sheet.
    let own = |names: &[&str]| sheets.iter().any(|sheet| restyles(sheet, names));
    if own(&["window", ".background"]) {
        window_cover = None;
    }
    if own(&[&format!(".{FILE_LIST_CLASS}")]) {
        list_cover = None;
    }
    pictures.window_drawn = window_cover.is_some();
    if list_cover.is_some()
        && let Some(picture) = &mut pictures.file_list
    {
        picture.uri = None;
    }
    picture_rules(css, &pictures);
    Shown {
        mark,
        buttons: pictures.button.is_some(),
        window_cover,
        list_cover,
    }
}

/// Replaces the style providers of the skin with those of the loaded one.
fn install() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let (loaded, chosen, mark) = CURRENT.with(|current| {
        let current = current.borrow();
        (
            current.loaded.clone(),
            current.accent.clone(),
            current.mark.clone(),
        )
    });
    let around = surroundings();
    let skin = &loaded.skin;
    let current_palette = palette(skin, &chosen, Mode::of(around.dark), around.high_contrast);
    let mut generated = style_sheet(&current_palette, skin.shape);
    // They name colours of the skin; none under high contrast.
    if !current_palette.colors.is_empty() {
        generated.extend(skin.rules.iter().copied());
    }
    // Pictures and their messages; none under high contrast.
    skin_pictures::keep(&loaded);
    let mut picture_messages = Vec::new();
    let sheets = if around.high_contrast {
        &[][..]
    } else {
        &loaded.style_sheets[..]
    };
    let shown = if !around.high_contrast && !loaded.pictures.is_empty() {
        let styled = style_pictures(
            &loaded,
            &chosen,
            &mark,
            Mode::of(around.dark),
            &mut picture_messages,
        );
        add_pictures(&mut generated, styled, sheets)
    } else {
        Shown::default()
    };
    let has_pictures = !around.high_contrast && !loaded.pictures.is_empty();
    let icons = skin_icons::install(
        &loaded,
        around.high_contrast,
        &theming::system_theme(),
        &mut picture_messages,
    );
    cover_picture::set(Slot::Window, shown.window_cover);
    cover_picture::set(Slot::FileList, shown.list_cover);
    let (mut providers, problems) = sheet_providers(&display, sheets);
    if !generated.is_empty() {
        providers.insert(0, add_provider(&generated, GENERATED));
    }
    let styled = !providers.is_empty();
    let state_priority = if styled {
        STATE_RULES
    } else {
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION
    };
    let mut state_rules = vec![resource_provider("state.css", state_priority)];
    if !sheets.is_empty() || has_pictures {
        state_rules.push(resource_provider("skin_guard.css", state_priority));
    }
    // Added last, so it wins over the guard's outline.
    if shown.buttons {
        state_rules.push(add_provider(BUTTON_FOCUS_RULES, state_priority));
    }
    let found = problems.borrow().clone();
    let messages = all_messages(&loaded, &chosen, picture_messages, found);
    let terminal = |mode| {
        let palette = palette(skin, &chosen, mode, around.high_contrast);
        Some((palette.get("view_fg_color")?, palette.get("view_bg_color")?))
    };
    apply_terminal(terminal(Mode::Light), terminal(Mode::Dark));

    let changed = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let old = std::mem::replace(&mut current.providers, providers);
        for provider in old
            .iter()
            .chain(&std::mem::replace(&mut current.state_rules, state_rules))
        {
            gtk::style_context_remove_provider_for_display(&display, provider);
        }
        current.styled = styled;
        current.icons = icons;
        current.picture_mark = shown.mark;
        let changed = current.messages != messages;
        current.messages = messages;
        changed
    });
    notify_listeners();
    if changed && !self::messages().is_empty() {
        match windows().first() {
            Some(window) => report_problems(window),
            None => CURRENT.with(|current| current.borrow_mut().untold = true),
        }
    }
}

/// Gives the terminals the view colours of the skin.
fn apply_terminal(light: Option<(Color, Color)>, dark: Option<(Color, Color)>) {
    #[cfg(embedded_terminal)]
    {
        let rgb = |color: Color| u32::from_be_bytes([0, color.red, color.green, color.blue]);
        let pair = |colors: Option<(Color, Color)>| colors.map(|(fg, bg)| (rgb(fg), rgb(bg)));
        lcmd_app::term::set_skin_colors(pair(light), pair(dark));
    }
    #[cfg(not(embedded_terminal))]
    let _ = (light, dark);
}
