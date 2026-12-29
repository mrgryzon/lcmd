//! GUI tests of the built-in terminal widget on a real shell: typing and
//! output, resizing, selection and copy, paste, scrollback.
//! Ignored: each must run in its own process (GTK initialises once).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;

use lcmd_app::term::{
    Backend, BackendEvent, SpawnRequest,
    builtin::{BuiltinBackend, view::TermView},
};

struct Harness {
    backend: BuiltinBackend,
    window: gtk::Window,
    events: Rc<RefCell<Vec<BackendEvent>>>,
    pid: i32,
}

impl Harness {
    fn new() -> Option<Self> {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return None;
        }
        libadwaita::init().unwrap();
        let backend = BuiltinBackend::new(1000);
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&events);
        backend.connect(Box::new(move |event| sink.borrow_mut().push(event)));
        let window = gtk::Window::new();
        window.set_default_size(700, 400);
        window.set_child(Some(backend.widget()));
        window.present();
        let mut harness = Self {
            backend,
            window,
            events,
            pid: 0,
        };
        harness.wait("window mapped", || harness.window.is_mapped());
        let spawned = Rc::new(RefCell::new(None));
        let done = Rc::clone(&spawned);
        harness.backend.spawn(
            SpawnRequest {
                directory: std::env::temp_dir().to_string_lossy().into_owned(),
                argv: vec!["/bin/sh".into(), "-i".into()],
                env: vec!["PS1=$ ".into(), "ENV=".into()],
            },
            Box::new(move |result| *done.borrow_mut() = Some(result.ok())),
        );
        harness.wait("shell started", || spawned.borrow().is_some());
        harness.pid = spawned.borrow().flatten().expect("the shell runs");
        harness.wait("prompt", || harness.text().contains('$'));
        Some(harness)
    }

    fn view(&self) -> &TermView {
        self.backend.view()
    }

    fn text(&self) -> String {
        self.backend.text().unwrap_or_default()
    }

    fn wait(&self, what: &str, predicate: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !predicate() && Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(predicate(), "timed out waiting for {what}");
    }

    fn type_line(&self, line: &str) {
        self.backend.feed_child(format!("{line}\n").as_bytes());
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn typing_runs_commands_and_shows_their_output() {
    let Some(h) = Harness::new() else { return };
    h.type_line("echo lcmd-$((6*7))");
    h.wait("output", || h.text().contains("lcmd-42"));
    assert!(h.events.borrow().contains(&BackendEvent::Contents));
    h.type_line("exit");
    h.wait("exit event", || {
        h.events
            .borrow()
            .iter()
            .any(|event| matches!(event, BackendEvent::Exited(_)))
    });
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_program_in_the_foreground_is_told_from_the_shell() {
    let Some(h) = Harness::new() else { return };
    assert_eq!(h.backend.foreground_group(h.pid), None);
    h.type_line("sleep 100");
    h.wait("sleep", || {
        h.backend
            .foreground_group(h.pid)
            .and_then(lcmd_core::platform::running_program::name)
            .as_deref()
            == Some("sleep")
    });
    h.backend.feed_child(b"\x03");
    h.wait("prompt", || h.backend.foreground_group(h.pid).is_none());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn resizing_the_widget_resizes_the_shell() {
    let Some(h) = Harness::new() else { return };
    let before = h.backend.column_count();
    assert!(before > 20);
    h.window.set_default_size(420, 300);
    h.wait("narrower", || h.backend.column_count() < before);
    let columns = h.backend.column_count();
    h.type_line("stty size");
    h.wait("stty answer", || h.text().contains(&format!(" {columns}")));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_text_grid_leaves_a_padding_on_every_side() {
    let Some(h) = Harness::new() else { return };
    let size = h.view().window_size();
    // The cell width is rounded up from a fraction: allow a pixel per column.
    let grid_width = i32::from(size.num_cols) * (i32::from(size.cell_width) - 1);
    let grid_height = i32::from(size.num_lines) * i32::from(size.cell_height);
    // At least 6 px on each side, so the grid never reaches the widget edge.
    assert!(
        grid_width + 12 <= h.view().width(),
        "{grid_width} in {}",
        h.view().width()
    );
    assert!(
        grid_height + 12 <= h.view().height(),
        "{grid_height} in {}",
        h.view().height()
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn selection_copies_text_and_paste_types_it() {
    let Some(h) = Harness::new() else { return };
    h.type_line("echo selectable-word");
    // The echoed command line contains the word too: wait for the output line
    // and the next prompt, after which bash has switched bracketed paste on again.
    h.wait("output and prompt", || {
        h.text().contains("\nselectable-word\n$")
    });
    h.backend.select_all();
    let selected = h.view().selected_text().expect("a selection");
    assert!(selected.contains("selectable-word"), "{selected}");
    h.view().copy();
    let copied = Rc::new(RefCell::new(None));
    let sink = Rc::clone(&copied);
    h.view()
        .clipboard()
        .read_text_async(None::<&gio::Cancellable>, move |result| {
            *sink.borrow_mut() = Some(result.ok().flatten().map(|text| text.to_string()));
        });
    h.wait("clipboard", || copied.borrow().is_some());
    assert!(
        copied
            .borrow()
            .clone()
            .flatten()
            .unwrap()
            .contains("selectable-word")
    );

    // bash turns bracketed paste on, so a pasted newline must not run it.
    h.view().paste_text("echo pasted-$((1+1))");
    h.wait("pasted text", || h.text().contains("echo pasted-$((1+1))"));
    h.backend.feed_child(b"\r");
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !h.text().contains("\npasted-2") && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(h.text().contains("\npasted-2"), "{:?}", h.text());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn bracketed_paste_wraps_the_text_when_the_program_asks() {
    let Some(h) = Harness::new() else { return };
    // Bash switches bracketed paste off when it runs a command, and that output
    // arrives asynchronously: a paste sent before it is processed would see the
    // mode (or lose an injected switch-on to it). So run `cat -v` behind a
    // marker, wait for the marker (written after the switch-off, in output
    // order), and only then switch the mode on and paste.
    h.type_line("echo ready-$((1+1)); cat -v");
    h.wait("shell running cat", || h.text().contains("\nready-2"));
    h.backend.feed_output(b"\x1b[?2004h");
    h.view().paste_text("one\ntwo");
    h.wait("markers echoed", || {
        let text = h.text();
        text.contains("^[[200~one") && text.contains("two^[[201~")
    });
    h.backend.feed_child(b"\x04");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn scrollback_keeps_old_lines_and_the_scrollbar_follows() {
    let Some(h) = Harness::new() else { return };
    h.type_line("i=0; while [ $i -lt 200 ]; do echo line-$i; i=$((i+1)); done");
    h.wait("end of output", || h.text().contains("line-199"));
    let text = h.text();
    assert!(text.contains("line-0\n") || text.starts_with("line-0") || text.contains("line-0"));
    let adjustment = h.view().adjustment();
    h.wait("scrollbar range", || {
        adjustment.upper() > adjustment.page_size()
    });
    // At the bottom after output; scroll up and back down.
    let bottom = adjustment.value();
    adjustment.set_value(0.0);
    h.wait("scrolled up", || adjustment.value() < bottom);
    adjustment.set_value(bottom);
    h.wait("scrolled down", || {
        (adjustment.value() - bottom).abs() < 1.0
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn near_white_text_stays_readable_in_the_light_theme() {
    use lcmd_app::term::builtin::colors::{MIN_CONTRAST, contrast_ratio};
    let Some(h) = Harness::new() else { return };
    let rgb = |value: u32| {
        let [_, r, g, b] = value.to_be_bytes();
        alacritty_terminal::vte::ansi::Rgb { r, g, b }
    };
    // Bright white (SGR 97), 256-colour white (231) and true-colour white,
    // as Q, Z and K written in octal so the echoed command has no such letters.
    h.type_line(r"printf '\033[97m\121\033[0m \033[38;5;231m\132\033[0m \033[38;2;255;255;255m\113\033[0m\n'");
    h.wait("coloured output", || h.text().contains("Q Z K"));
    h.backend.set_dark(false);
    let light = |ch| {
        let (foreground, background) = h.view().colors_of(ch).expect("cell");
        contrast_ratio(rgb(foreground), rgb(background))
    };
    assert!(light('Q') >= MIN_CONTRAST, "bright white: {}", light('Q'));
    assert!(light('Z') >= MIN_CONTRAST, "palette white: {}", light('Z'));
    // True colour is drawn exactly.
    assert_eq!(h.view().colors_of('K').map(|c| c.0), Some(0xff_ff_ff));
    // Following the theme: on the dark background bright white is untouched.
    h.backend.set_dark(true);
    assert_eq!(h.view().colors_of('Q').map(|c| c.0), Some(0xff_ff_ff));
}
