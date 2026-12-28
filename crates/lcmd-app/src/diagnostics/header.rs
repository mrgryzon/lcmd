//! The facts about this run: versions, platform, display, input method.

use std::sync::OnceLock;

use gtk::prelude::*;
use lcmd_core::diagnostics as core;

/// The git commit this build is from, when the build knew it.
pub(super) const GIT_HASH: Option<&str> = option_env!("LCMD_GIT_HASH");
const PROFILE: &str = if cfg!(debug_assertions) {
    "debug"
} else {
    "release"
};

/// What goes at the top of a diagnostic log and in the About dialog's debug
/// information. No names, paths or settings values other than the switches
/// that change how the program behaves.
pub(crate) fn header_lines() -> Vec<String> {
    let mut lines = vec![
        format!(
            "lcmd {} ({}, {PROFILE} build)",
            lcmd_core::VERSION,
            GIT_HASH.unwrap_or("no git hash")
        ),
        format!(
            "target: {}-{}",
            std::env::consts::ARCH,
            std::env::consts::OS
        ),
        format!("system: {}", os_description()),
        format!(
            "GTK {}.{}.{} (built for 4.18), libadwaita {}.{}.{} (built for 1.7), GLib {}",
            gtk::major_version(),
            gtk::minor_version(),
            gtk::micro_version(),
            libadwaita::major_version(),
            libadwaita::minor_version(),
            libadwaita::micro_version(),
            glib_version(),
        ),
        format!(
            "terminal: {}",
            if cfg!(vte_terminal) {
                "VTE (compiled in, 0.80 or newer)"
            } else if cfg!(builtin_terminal) {
                "built-in emulator"
            } else {
                "none"
            }
        ),
        format!("display: {}", display_description()),
        format!(
            "input method: module {}, system input method {}",
            crate::window::input_method::active_module(),
            crate::window::input_method::describe()
        ),
        format!("locale: {}", locale_description()),
    ];
    let packaging: Vec<&str> = [("FLATPAK_ID", "Flatpak"), ("APPIMAGE", "AppImage")]
        .into_iter()
        .filter(|(variable, _)| std::env::var_os(variable).is_some())
        .map(|(_, name)| name)
        .collect();
    if !packaging.is_empty() {
        lines.push(format!("packaging: {}", packaging.join(", ")));
    }
    lines.push(lcmd_core::portable::status_line());
    if let Some(dir) = core::crash_dump_dir() {
        lines.push(format!("crash dumps: {}", dir.display()));
    } else if cfg!(windows) && lcmd_core::portable::is_active() {
        lines.push("crash dumps: not collected in portable mode".to_owned());
    }
    lines
}

/// The header as the text of the About dialog's debug information, with the
/// home directory shown as `~`.
pub(crate) fn debug_info() -> String {
    let home = glib::home_dir().to_string_lossy().into_owned();
    let mut text: Vec<String> = header_lines()
        .iter()
        .map(|line| core::redact(line, &home))
        .collect();
    text.push(format!(
        "diagnostic log: {}",
        if core::log_active() { "on" } else { "off" }
    ));
    // Not in the log itself, which is in that folder anyway.
    if let Some(dir) = core::log_dir() {
        text.push(core::redact(
            &format!("diagnostic log folder: {}", dir.display()),
            &home,
        ));
    }
    text.push(String::new());
    text.push("latest events:".to_owned());
    text.extend(core::ring_lines());
    text.join("\n")
}

fn glib_version() -> String {
    // GLib offers no call for its version at run time, only a check.
    let mut minor = 0;
    while glib::check_version(2, minor + 1, 0).is_none() {
        minor += 1;
    }
    let mut micro = 0;
    while glib::check_version(2, minor, micro + 1).is_none() {
        micro += 1;
    }
    format!("2.{minor}.{micro}")
}

fn display_description() -> String {
    let Some(display) = gtk::gdk::Display::default() else {
        return "none".to_owned();
    };
    let name = display.type_().name();
    let backend = ["X11", "Wayland", "Win32", "Broadway", "MacOS"]
        .iter()
        .find(|backend| name.contains(**backend))
        .copied()
        .unwrap_or(name);
    let scales: Vec<String> = display
        .monitors()
        .iter::<gtk::gdk::Monitor>()
        .filter_map(Result::ok)
        .map(|monitor| format!("{}", monitor.scale()))
        .collect();
    format!("{backend}, scale {}", scales.join("/"))
}

fn locale_description() -> String {
    glib::language_names()
        .iter()
        .take(3)
        .map(glib::GString::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn os_description() -> &'static str {
    static DESCRIPTION: OnceLock<String> = OnceLock::new();
    DESCRIPTION.get_or_init(|| {
        let pretty = glib::os_info("PRETTY_NAME").map(|name| name.to_string());
        #[cfg(windows)]
        let pretty = pretty.or_else(windows_version);
        pretty.unwrap_or_else(|| std::env::consts::OS.to_owned())
    })
}

/// "Microsoft Windows [Version 10.0.26100.1]" from `ver`, run without a
/// console window.
#[cfg(windows)]
fn windows_version() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("cmd")
        .args(["/C", "ver"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}
