//! The built-in terminal backend: the `alacritty_terminal` emulator on a pty
//! (`ConPTY` on Windows), drawn by [`view::TermView`].
//!
//! The shell integration reports its directory and the `cd` acknowledgements
//! as window titles (`ESC ] 2 ; lcmd:<URI>` or `lcmd-path:<path>`), because
//! the emulator hands titles to the application but drops OSC 7; `ConPTY`
//! forwards titles too. See [`title_report`].

pub mod colors;
pub mod emulator;
pub mod keys;
pub mod view;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use alacritty_terminal::event::Event;
use alacritty_terminal::term::ClipboardType;
use gtk::pango;
use gtk::prelude::*;

use self::emulator::{Emulator, Listener};
use self::view::TermView;
use super::{Backend, BackendEvent, SpawnDone, SpawnRequest};

const DARK_CLASS: &str = "lcmd-terminal-dark";
const LIGHT_CLASS: &str = "lcmd-terminal-light";

thread_local! {
    static SCHEME_CSS: std::cell::RefCell<Option<gtk::CssProvider>> =
        const { std::cell::RefCell::new(None) };
}

/// The CSS that gives the box around the terminal view and its scrollbar the
/// terminal's own background and a matching slider, whatever the app's light or
/// dark style. The colours come from the shared palette.
fn scheme_css() -> String {
    let css = |class: &str, dark: bool, slider: &str| {
        let background = super::palette::theme(dark).background;
        format!(
            ".{class} {{ background-color: #{background:06x}; }}\n\
             .{class} scrollbar slider {{ background-color: {slider}; }}\n"
        )
    };
    format!(
        "{}{}",
        css(DARK_CLASS, true, "alpha(@light_1, 0.45)"),
        css(LIGHT_CLASS, false, "alpha(@dark_5, 0.45)"),
    )
}

/// Loads (once) the CSS of [`scheme_css`].
fn install_scheme_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    SCHEME_CSS.with(|slot| {
        slot.borrow_mut().get_or_insert_with(|| {
            let provider = gtk::CssProvider::new();
            provider.load_from_string(&scheme_css());
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            provider
        });
    });
}

/// Reloads the CSS after the colours of the palette changed.
pub(super) fn refresh_scheme_css() {
    SCHEME_CSS.with(|slot| {
        if let Some(provider) = slot.borrow().as_ref() {
            provider.load_from_string(&scheme_css());
        }
    });
}

type Handler = Rc<dyn Fn(BackendEvent)>;

/// What the backend shares with its widget's callbacks and its event task.
struct Inner {
    view: TermView,
    scrollback: u32,
    handler: RefCell<Option<Handler>>,
    emulator: RefCell<Option<Emulator>>,
    exited: Cell<bool>,
    dark: Cell<bool>,
    /// The emulator's events, once the shell is started.
    events: async_channel::Receiver<Event>,
    /// Cleared when a queued redraw request is taken.
    wakeup: Arc<AtomicBool>,
    /// Given to the emulator when the shell starts.
    listener: Listener,
    draining: Cell<bool>,
    /// Parses output injected by [`Backend::feed_output`].
    injected: RefCell<alacritty_terminal::vte::ansi::Processor>,
}

impl Inner {
    fn emit(&self, event: BackendEvent) {
        let handler = self.handler.borrow().clone();
        if let Some(handler) = handler {
            handler(event);
        }
    }

    fn write(&self, bytes: Vec<u8>) {
        if let Some(emulator) = self.emulator.borrow().as_ref() {
            emulator.write(bytes);
        }
    }

    /// Handle the events that are queued, in order. Not re-entrant: a handler
    /// that ends up here again leaves the rest to the outer call.
    fn drain(&self) {
        if self.draining.replace(true) {
            return;
        }
        while let Ok(event) = self.events.try_recv() {
            self.handle(event);
        }
        self.draining.set(false);
    }

    fn handle(&self, event: Event) {
        match event {
            Event::Wakeup => {
                self.wakeup
                    .store(false, std::sync::atomic::Ordering::Release);
                self.view.refresh();
                self.emit(BackendEvent::Contents);
            }
            Event::Title(title) => {
                if let Some(uri) = title_report(&title) {
                    self.emit(BackendEvent::DirectoryUri(uri));
                }
            }
            Event::ChildExit(status) => {
                self.exited.set(true);
                self.emit(BackendEvent::Exited(wait_status(status)));
            }
            Event::Exit => {
                if !self.exited.replace(true) {
                    self.emit(BackendEvent::Exited(0));
                }
            }
            Event::PtyWrite(text) => self.write(text.into_bytes()),
            Event::ColorRequest(index, format) => {
                let palette = self.view.palette();
                let color = match index {
                    257 => palette.background(),
                    256 | 258.. => palette.foreground(),
                    index => palette.indexed(index),
                };
                self.write(format(color).into_bytes());
            }
            Event::TextAreaSizeRequest(format) => {
                self.write(format(self.view.window_size()).into_bytes());
            }
            Event::ClipboardStore(kind, text) => {
                self.view
                    .store_clipboard(&text, matches!(kind, ClipboardType::Selection));
            }
            Event::CursorBlinkingChange | Event::MouseCursorDirty => self.view.queue_draw(),
            Event::ClipboardLoad(..) | Event::ResetTitle | Event::Bell => {}
        }
    }
}

/// The terminal of the Windows build, and a developer option on Linux.
pub struct BuiltinBackend {
    root: gtk::Widget,
    inner: Rc<Inner>,
}

impl BuiltinBackend {
    /// The drawing widget (for tests and the backend's own wiring).
    #[must_use]
    pub fn view(&self) -> &TermView {
        &self.inner.view
    }

    #[must_use]
    pub fn new(scrollback: u32) -> Self {
        install_scheme_css();
        let view = TermView::new();
        let scrollbar = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&view.adjustment()));
        scrollbar.set_focusable(false);
        scrollbar.set_can_focus(false);
        let container = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        container.set_hexpand(true);
        container.set_vexpand(true);
        container.append(&view);
        container.append(&scrollbar);
        install_clipboard_keys(&container, &view);

        let (listener, events, wakeup) = Listener::channel();
        let inner = Rc::new(Inner {
            view: view.clone(),
            events: events.clone(),
            wakeup,
            listener,
            draining: Cell::new(false),
            scrollback,
            handler: RefCell::new(None),
            emulator: RefCell::new(None),
            exited: Cell::new(false),
            dark: Cell::new(false),
            injected: RefCell::default(),
        });
        let weak = Rc::downgrade(&inner);
        view.connect_input(move |bytes| {
            if let Some(inner) = weak.upgrade() {
                inner.write(bytes);
            }
        });
        let weak = Rc::downgrade(&inner);
        view.connect_resized(move |size| {
            if let Some(inner) = weak.upgrade()
                && let Some(emulator) = inner.emulator.borrow().as_ref()
            {
                emulator.resize(size);
            }
        });
        let weak = Rc::downgrade(&inner);
        view.connect_submitted(move || {
            if let Some(inner) = weak.upgrade() {
                inner.emit(BackendEvent::Submitted);
            }
        });
        // The emulator's thread queues its events; this takes them on the
        // main loop (and `settle` earlier, when someone needs the state now).
        let weak = Rc::downgrade(&inner);
        glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                inner.handle(event);
                inner.drain();
            }
        });
        Self {
            root: container.upcast(),
            inner,
        }
    }
}

impl Backend for BuiltinBackend {
    fn widget(&self) -> &gtk::Widget {
        &self.root
    }

    fn connect(&self, handler: Box<dyn Fn(BackendEvent)>) {
        *self.inner.handler.borrow_mut() = Some(Rc::from(handler));
    }

    fn spawn(&self, request: SpawnRequest, done: SpawnDone) {
        let size = self.inner.view.window_size();
        let result = Emulator::spawn(
            &request,
            self.inner.scrollback,
            size,
            self.inner.listener.clone(),
        );
        match result {
            Ok(emulator) => {
                let pid = emulator.pid();
                self.inner
                    .view
                    .set_term(std::sync::Arc::clone(emulator.term()));
                *self.inner.emulator.borrow_mut() = Some(emulator);
                glib::idle_add_local_once(move || done(Ok(pid)));
            }
            Err(error) => {
                let error = glib::Error::new(gio::IOErrorEnum::Failed, &error.to_string());
                glib::idle_add_local_once(move || done(Err(error)));
            }
        }
    }

    fn cancel_spawn(&self) {}

    fn settle(&self) {
        self.inner.drain();
    }

    fn feed_child(&self, bytes: &[u8]) {
        self.inner.write(normalize_input(bytes));
    }

    fn cursor_column(&self) -> i64 {
        i64::try_from(self.inner.view.cursor_column()).unwrap_or(0)
    }

    fn column_count(&self) -> i64 {
        i64::try_from(self.inner.view.columns()).unwrap_or(0)
    }

    fn foreground_idle(&self, _pid: i32) -> bool {
        self.inner
            .emulator
            .borrow()
            .as_ref()
            .is_none_or(Emulator::foreground_idle)
    }

    #[cfg(target_os = "linux")]
    fn foreground_group(&self, _pid: i32) -> Option<i32> {
        self.inner
            .emulator
            .borrow()
            .as_ref()
            .and_then(Emulator::foreground_group)
    }

    fn set_font(&self, font: Option<&pango::FontDescription>) {
        self.inner.view.set_font(font);
    }

    fn set_dark(&self, dark: bool) {
        self.inner.dark.set(dark);
        self.inner.view.set_dark(dark);
        // The scrollbar and the box around it follow the terminal, not the app.
        for (class, on) in [(DARK_CLASS, dark), (LIGHT_CLASS, !dark)] {
            if on {
                self.root.add_css_class(class);
            } else {
                self.root.remove_css_class(class);
            }
        }
    }

    fn is_dark(&self) -> bool {
        self.inner.dark.get()
    }

    fn text(&self) -> Option<String> {
        self.inner.view.text()
    }

    fn select_all(&self) {
        self.inner.view.select_all();
    }

    fn focus(&self) -> bool {
        self.inner.view.grab_focus()
    }

    fn font(&self) -> Option<pango::FontDescription> {
        Some(self.inner.view.font())
    }

    fn feed_output(&self, bytes: &[u8]) {
        let term = self.inner.view.term();
        if let Some(term) = term {
            self.inner
                .injected
                .borrow_mut()
                .advance(&mut *term.lock(), bytes);
            self.inner.view.refresh();
        }
    }
}

/// The shell integration's report in a window title, as an OSC 7 style URI:
/// `lcmd:<URI>` as is, `lcmd-path:<path>` (what cmd's `PROMPT` can write) as
/// a `file://` URI.
#[must_use]
pub fn title_report(title: &str) -> Option<String> {
    // `lcmd<count>:` (PowerShell: the count keeps the title changing).
    if let Some(rest) = title.strip_prefix("lcmd") {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        if let Some(uri) = rest.strip_prefix(':') {
            return Some(uri.to_owned());
        }
    }
    // `lcmd-path:<path>|<time>` (cmd).
    let path = title.strip_prefix("lcmd-path:")?;
    // cmd appends " - <command>" to the title while a command runs: that is
    // not a prompt, only the time (digits, `:`, `.`, `,`, spaces) may follow.
    let (path, time) = path.rsplit_once('|')?;
    if !time
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, ':' | '.' | ',' | ' '))
    {
        return None;
    }
    crate::shell_integration::uri_from_windows_path(path)
}

/// Input as the shell's console wants it: Enter is a carriage return on
/// Windows (a line feed is Ctrl+J there), unchanged elsewhere.
fn normalize_input(bytes: &[u8]) -> Vec<u8> {
    if cfg!(windows) {
        windows_input(bytes)
    } else {
        bytes.to_vec()
    }
}

fn windows_input(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    let mut iterator = bytes.iter().copied().peekable();
    while let Some(byte) = iterator.next() {
        match byte {
            b'\r' => {
                if iterator.peek() == Some(&b'\n') {
                    iterator.next();
                }
                result.push(b'\r');
            }
            b'\n' => result.push(b'\r'),
            other => result.push(other),
        }
    }
    result
}

/// The exit status as the wait status VTE would report.
fn wait_status(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        std::os::unix::process::ExitStatusExt::into_raw(status)
    }
    #[cfg(not(unix))]
    {
        status.code().unwrap_or(0)
    }
}

/// Ctrl+Shift+C and Ctrl+Shift+V copy and paste (in the capture phase, ahead
/// of everything else, as with VTE).
fn install_clipboard_keys(container: &gtk::Box, view: &TermView) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = view.downgrade();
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
        let Some(view) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        match key {
            gtk::gdk::Key::c | gtk::gdk::Key::C => view.copy(),
            gtk::gdk::Key::v | gtk::gdk::Key::V => view.paste(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    container.add_controller(keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_carry_the_integration_reports() {
        assert_eq!(
            title_report("lcmd:file:///C:/a%20b#lcmd-ack=3").as_deref(),
            Some("file:///C:/a%20b#lcmd-ack=3")
        );
        assert_eq!(
            title_report(r"lcmd-path:C:\Users\a b| 3:04:05.67").as_deref(),
            Some("file:///C:/Users/a%20b")
        );
        assert_eq!(
            title_report("lcmd12:file:///C:/a#lcmd-ack=3").as_deref(),
            Some("file:///C:/a#lcmd-ack=3")
        );
        assert_eq!(
            title_report(r"lcmd-path:C:\Users\a b|3:04:05,67").as_deref(),
            Some("file:///C:/Users/a%20b")
        );
        assert_eq!(
            title_report(r"lcmd-path:C:\x| 3:04:05.67 - ping  -t 127.0.0.1"),
            None
        );
        assert_eq!(title_report(r"lcmd-path:C:\x"), None);
        assert_eq!(title_report("Windows PowerShell"), None);
        assert_eq!(title_report("lcmd"), None);
    }

    #[test]
    fn windows_input_ends_lines_with_a_carriage_return() {
        assert_eq!(windows_input(b"a\nb\r\nc\rd"), b"a\rb\rc\rd");
        assert_eq!(windows_input(b"\x1b[1;5Fplain"), b"\x1b[1;5Fplain");
    }
}
