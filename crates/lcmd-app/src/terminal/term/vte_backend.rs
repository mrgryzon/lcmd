//! The VTE terminal widget (Linux).

use std::cell::Cell;
use std::rc::Rc;

use gio::prelude::*;
use gtk::pango;
use gtk::prelude::*;
use vte::prelude::*;

use super::palette::{self, rgba};
use super::{Backend, BackendEvent, SpawnDone, SpawnRequest};

pub struct VteBackend {
    terminal: vte::Terminal,
    root: gtk::Widget,
    cancellable: gio::Cancellable,
    dark: Cell<bool>,
}

impl VteBackend {
    pub fn new(scrollback: u32) -> Self {
        let terminal = vte::Terminal::new();
        terminal.set_hexpand(true);
        terminal.set_vexpand(true);
        terminal.set_scroll_on_keystroke(true);
        terminal.set_scrollback_lines(i64::from(scrollback));
        install_clipboard_keys(&terminal);
        Self {
            root: terminal.clone().upcast(),
            terminal,
            cancellable: gio::Cancellable::new(),
            dark: Cell::new(false),
        }
    }
}

impl Backend for VteBackend {
    fn widget(&self) -> &gtk::Widget {
        &self.root
    }

    fn connect(&self, handler: Box<dyn Fn(BackendEvent)>) {
        let handler: Rc<dyn Fn(BackendEvent)> = Rc::from(handler);
        let contents = Rc::clone(&handler);
        self.terminal
            .connect_contents_changed(move |_| contents(BackendEvent::Contents));
        let exited = Rc::clone(&handler);
        self.terminal
            .connect_child_exited(move |_, status| exited(BackendEvent::Exited(status)));
        self.terminal
            .connect_current_directory_uri_changed(move |terminal| {
                if let Some(uri) = terminal.current_directory_uri() {
                    handler(BackendEvent::DirectoryUri(uri.to_string()));
                }
            });
    }

    fn spawn(&self, request: SpawnRequest, done: SpawnDone) {
        let argv: Vec<&str> = request.argv.iter().map(String::as_str).collect();
        let env: Vec<&str> = request.env.iter().map(String::as_str).collect();
        self.terminal.spawn_async(
            vte::PtyFlags::DEFAULT,
            Some(&request.directory),
            &argv,
            &env,
            glib::SpawnFlags::SEARCH_PATH,
            || {},
            -1,
            Some(&self.cancellable),
            move |result| done(result.map(|pid| pid.0)),
        );
    }

    fn cancel_spawn(&self) {
        self.cancellable.cancel();
    }

    fn feed_child(&self, bytes: &[u8]) {
        self.terminal.feed_child(bytes);
    }

    fn cursor_column(&self) -> i64 {
        self.terminal.cursor_position().0
    }

    fn column_count(&self) -> i64 {
        self.terminal.column_count()
    }

    fn foreground_idle(&self, pid: i32) -> bool {
        let Some(pty) = self.terminal.pty() else {
            return true;
        };
        rustix::termios::tcgetpgrp(pty.fd())
            .map_or(true, |group| group.as_raw_nonzero().get() == pid)
    }

    #[cfg(target_os = "linux")]
    fn foreground_group(&self, pid: i32) -> Option<i32> {
        let group = rustix::termios::tcgetpgrp(self.terminal.pty()?.fd()).ok()?;
        Some(group.as_raw_nonzero().get()).filter(|group| *group != pid)
    }

    fn set_font(&self, font: Option<&pango::FontDescription>) {
        self.terminal.set_font(font);
    }

    fn is_dark(&self) -> bool {
        self.dark.get()
    }

    fn set_dark(&self, dark: bool) {
        self.dark.set(dark);
        let theme = palette::theme(dark);
        let foreground = rgba(theme.foreground);
        let background = rgba(theme.background);
        let colors = theme.ansi.map(rgba);
        let colors: Vec<_> = colors.iter().collect();
        self.terminal
            .set_colors(Some(&foreground), Some(&background), &colors);
        self.terminal.set_color_cursor(Some(&foreground));
        self.terminal.set_color_cursor_foreground(Some(&background));
    }

    /// Read straight from the VTE screen: the shell may run hidden (never
    /// realized), and VTE's clipboard objects only exist once realized, so
    /// `select_all`/`copy_clipboard` on it dereference a null pointer and
    /// abort libstdc++ builds with assertions enabled.
    fn text(&self) -> Option<String> {
        let stream = gio::MemoryOutputStream::new_resizable();
        self.terminal
            .write_contents_sync(&stream, vte::WriteFlags::Default, None::<&gio::Cancellable>)
            .ok()?;
        stream.close(None::<&gio::Cancellable>).ok()?;
        Some(String::from_utf8_lossy(&stream.steal_as_bytes()).into_owned())
    }

    fn select_all(&self) {
        self.terminal.select_all();
    }

    fn font(&self) -> Option<pango::FontDescription> {
        self.terminal.font()
    }

    fn feed_output(&self, bytes: &[u8]) {
        self.terminal.feed(bytes);
    }

    fn focus(&self) -> bool {
        self.terminal.grab_focus()
    }
}

/// Ctrl+Shift+C and Ctrl+Shift+V copy and paste, as in other terminals.
fn install_clipboard_keys(widget: &vte::Terminal) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_widget = widget.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let relevant = modifiers
            & (gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::SHIFT_MASK
                | gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::SUPER_MASK
                | gtk::gdk::ModifierType::META_MASK
                | gtk::gdk::ModifierType::HYPER_MASK);
        if relevant != (gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::SHIFT_MASK) {
            return glib::Propagation::Proceed;
        }
        let Some(widget) = weak_widget.upgrade() else {
            return glib::Propagation::Proceed;
        };
        match key {
            gtk::gdk::Key::c | gtk::gdk::Key::C => {
                widget.copy_clipboard_format(vte::Format::Text);
            }
            gtk::gdk::Key::v | gtk::gdk::Key::V => widget.paste_clipboard(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    widget.add_controller(keys);
}
