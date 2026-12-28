//! SIGTERM and SIGHUP (`kill`, a stopped service, a closed terminal): the
//! session is saved and lcmd quits without questions. A second signal ends it
//! at once, also when the main loop no longer answers.

use signal_hook::consts::{SIGHUP, SIGTERM};
use signal_hook::iterator::Signals;

use crate::window::{quit, session_windows};

/// Starts the thread that waits for the signals; it sleeps until one comes.
pub(crate) fn install(application: &libadwaita::Application) {
    let mut wanted = vec![SIGTERM];
    // Started with `nohup`: a hangup stays ignored.
    if !ignored(SIGHUP) {
        wanted.push(SIGHUP);
    }
    let mut signals = match Signals::new(wanted) {
        Ok(signals) => signals,
        Err(error) => {
            eprintln!("Could not watch for signals: {error}");
            return;
        }
    };
    let application: glib::SendWeakRef<libadwaita::Application> =
        gtk::prelude::ObjectExt::downgrade(application).into();
    std::thread::spawn(move || {
        let mut told = false;
        for signal in signals.forever() {
            if told {
                let _ = signal_hook::low_level::emulate_default_handler(signal);
            }
            told = true;
            let application = application.clone();
            glib::idle_add_once(move || {
                if let Some(application) = application.upgrade() {
                    end(&application);
                }
            });
        }
    });
}

fn end(application: &libadwaita::Application) {
    use gtk::prelude::ApplicationExt as _;
    let window = session_windows::last_active();
    match window {
        Some(window) => {
            // First: whatever follows may be cut short.
            crate::window::session_autosave::save_now(&window);
            quit::terminate(&window);
        }
        None => application.quit(),
    }
}

/// Whether the process was started with `signal` ignored.
fn ignored(signal: i32) -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let mask = status
                .lines()
                .find_map(|line| line.strip_prefix("SigIgn:"))?;
            u64::from_str_radix(mask.trim(), 16).ok()
        })
        .is_some_and(|mask| mask & (1 << (signal - 1)) != 0)
}
