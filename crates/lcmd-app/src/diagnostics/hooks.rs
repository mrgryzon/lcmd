//! The `GLib` log writer and the panic hook.

use std::sync::{Mutex, Once, PoisonError};

use lcmd_core::diagnostics::{self as core, Kind};

/// The header of the run, kept for the panic hook: it must not call GTK,
/// which is not safe from another thread or while the program unwinds.
static HEADER: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(super) fn remember_header(lines: &[String]) {
    *HEADER.lock().unwrap_or_else(PoisonError::into_inner) = lines.to_vec();
}

/// Installs the log writer and the panic hook, once (and starts the clock
/// the breadcrumbs are timed by). Called first thing in `main`.
pub(crate) fn install_hooks() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        core::init(&glib::home_dir().to_string_lossy());
        core::breadcrumb(Kind::Info, &format!("lcmd {} starts", lcmd_core::VERSION));
        install_log_writer();
        install_panic_hook();
    });
}

/// Warnings, criticals and errors of every `GLib` domain (GTK, GIO, Pango,
/// libadwaita, ...) become breadcrumbs; then the `GLib` own writer prints them
/// as it always did.
fn install_log_writer() {
    glib::log_set_writer_func(|level, fields| {
        if matches!(
            level,
            glib::LogLevel::Warning | glib::LogLevel::Critical | glib::LogLevel::Error
        ) {
            let field = |name: &str| {
                fields
                    .iter()
                    .find(|field| field.key() == name)
                    .and_then(glib::LogField::value_str)
            };
            let word = match level {
                glib::LogLevel::Error => "error",
                glib::LogLevel::Critical => "critical",
                _ => "warning",
            };
            core::breadcrumb(
                Kind::Library,
                &format!(
                    "{} {word}: {}",
                    field("GLIB_DOMAIN").unwrap_or("(no domain)"),
                    field("MESSAGE").unwrap_or("")
                ),
            );
        }
        glib::log_writer_default(level, fields)
    });
}

/// A panic is written to the log, with its backtrace and the latest events,
/// to the record of this run and to the standard error output, then the
/// previous hook runs.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let what = format!("thread '{}' {info}", thread.name().unwrap_or("<unnamed>"));
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let header = HEADER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let report = core::panic_report(&what, &backtrace, &header);
        super::crash::record_panic(&report);
        eprintln!("{report}");
        previous(info);
    }));
}
