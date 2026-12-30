//! Terminal widget backends.
//!
//! [`crate::terminal::Terminal`] owns the shell logic (following the panels,
//! input ordering, busy detection); a [`Backend`] is the widget that shows the
//! shell and runs it on a pseudo-terminal:
//!
//! - `vte_backend` (Linux, feature `terminal`): `VTE`, the default there;
//! - `builtin` (feature `builtin-terminal`): an `alacritty_terminal` emulator
//!   drawn by a GTK widget of our own, on a Unix pty or the Windows `ConPTY`. It
//!   is the terminal of the Windows build. On Linux it is selected by the
//!   developer switch `LCMD_TERMINAL_BACKEND=builtin` (used by the GUI tests
//!   to cover it in the Linux container); it is not a setting.

use std::rc::Rc;

use gtk::pango;

#[cfg(builtin_terminal)]
pub mod builtin;
pub mod palette;
#[cfg(vte_terminal)]
mod vte_backend;

/// What a backend reports to the shell logic, on the GTK main thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendEvent {
    /// The screen content changed.
    Contents,
    /// The shell reported its directory: an OSC 7 style `file://` URI,
    /// possibly with the integration's fragment.
    DirectoryUri(String),
    /// The user pressed Enter at the prompt (backends that see the keys).
    Submitted,
    /// The shell exited, with its wait status.
    Exited(i32),
}

/// How to start the shell.
#[derive(Debug, Clone)]
pub struct SpawnRequest {
    /// Absolute working directory.
    pub directory: String,
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// Extra `NAME=value` environment variables.
    pub env: Vec<String>,
}

/// The completion of [`Backend::spawn`]: the shell's process id or the error.
pub type SpawnDone = Box<dyn FnOnce(Result<i32, glib::Error>)>;

/// A terminal widget with its pseudo-terminal and shell.
pub trait Backend {
    /// The widget to parent into a container.
    fn widget(&self) -> &gtk::Widget;
    /// Where [`BackendEvent`]s go; call once, before [`Backend::spawn`].
    fn connect(&self, handler: Box<dyn Fn(BackendEvent)>);
    /// Start the shell; `done` runs on the main loop, never inside this call.
    fn spawn(&self, request: SpawnRequest, done: SpawnDone);
    /// Abandon a spawn that is still pending.
    fn cancel_spawn(&self);
    /// Handle what the shell has already sent (reports in the queue of a
    /// backend that reads on another thread) before the caller looks at the
    /// state.
    fn settle(&self) {}
    /// Write bytes to the shell as if typed.
    fn feed_child(&self, bytes: &[u8]);
    /// Column of the cursor on its line.
    fn cursor_column(&self) -> i64;
    /// Width of the screen in columns.
    fn column_count(&self) -> i64;
    /// Whether the shell with process id `pid` is the foreground process
    /// group of its terminal (always true where there is no such notion).
    fn foreground_idle(&self, pid: i32) -> bool;
    /// The process group in the foreground of the terminal when it is not
    /// that of the shell `pid`: what runs there now.
    #[cfg(target_os = "linux")]
    fn foreground_group(&self, pid: i32) -> Option<i32>;
    /// Use `font` (`None`: the system monospace font).
    fn set_font(&self, font: Option<&pango::FontDescription>);
    /// Apply the light or dark theme colours.
    fn set_dark(&self, dark: bool);
    /// Whether the dark theme colours are applied (the last [`Backend::set_dark`]).
    fn is_dark(&self) -> bool;
    /// Scrollback and screen text.
    fn text(&self) -> Option<String>;
    /// Select everything.
    fn select_all(&self);
    /// The font in use (`None`: the widget's default).
    fn font(&self) -> Option<pango::FontDescription>;
    /// Process `bytes` as output of the shell, without involving it.
    fn feed_output(&self, bytes: &[u8]);
    /// Give the terminal keyboard focus; false if GTK cannot.
    fn focus(&self) -> bool;
}

/// Which backend a new terminal uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    #[cfg(vte_terminal)]
    Vte,
    #[cfg(builtin_terminal)]
    Builtin,
}

/// The foreground and background a skin gives the terminals in light and in
/// dark (`0xRRGGBB`), `None` for the usual ones. Terminals show them from the
/// next time their colour scheme is set.
pub fn set_skin_colors(light: Option<(u32, u32)>, dark: Option<(u32, u32)>) {
    palette::set_skin(light, dark);
    #[cfg(builtin_terminal)]
    builtin::refresh_scheme_css();
}

/// The backend for new terminals: VTE on Linux unless the developer switch
/// `LCMD_TERMINAL_BACKEND=builtin` asks for the built-in emulator; the
/// built-in emulator everywhere else.
#[must_use]
pub fn kind() -> Kind {
    #[cfg(all(vte_terminal, builtin_terminal))]
    {
        if std::env::var("LCMD_TERMINAL_BACKEND").is_ok_and(|value| value == "builtin") {
            Kind::Builtin
        } else {
            Kind::Vte
        }
    }
    #[cfg(all(vte_terminal, not(builtin_terminal)))]
    {
        Kind::Vte
    }
    #[cfg(not(vte_terminal))]
    {
        Kind::Builtin
    }
}

/// The backend for a shell whose reports come in window titles only (a
/// distribution of WSL): the built-in emulator, which hands them on.
#[must_use]
pub fn titles_kind() -> Kind {
    #[cfg(builtin_terminal)]
    {
        Kind::Builtin
    }
    #[cfg(not(builtin_terminal))]
    {
        kind()
    }
}

/// A new backend of `kind`, with `scrollback` lines of history.
#[must_use]
pub fn new_backend(kind: Kind, scrollback: u32) -> Rc<dyn Backend> {
    match kind {
        #[cfg(vte_terminal)]
        Kind::Vte => Rc::new(vte_backend::VteBackend::new(scrollback)),
        #[cfg(builtin_terminal)]
        Kind::Builtin => Rc::new(builtin::BuiltinBackend::new(scrollback)),
    }
}
