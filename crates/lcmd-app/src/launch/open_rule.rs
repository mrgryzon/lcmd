//! Opening a file with the application of an "Open with" launch rule. The file
//! is not run. The route is that of the file associations and the default
//! applications: a local file as it is, a remote one by its URI (installed
//! applications only, like the default application), a member of an archive or
//! disk image, or a file that no application can read by its address, from a
//! temporary copy.
//!
//! An application that is gone is never replaced by another one: a notice
//! names it and offers to choose again.

use gtk::prelude::*;
use lcmd_core::{Entry, LaunchRule, Location, RuleApplication};

use super::open_with::{find_application, is_rule_command, out_of_reach_message, pick_application};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// Opens `entry` with the application of `rule`.
pub(crate) fn open(window: &LcmdWindow, entry: &Entry, rule: &LaunchRule) {
    if crate::archives::archive_open::refuse_special(window, entry) {
        return;
    }
    // Checked first, so that no member is extracted for nothing.
    let found = match rule.application() {
        Some(RuleApplication::Desktop(id)) => {
            let app = find_application(id);
            if app.is_none() {
                let name = id.strip_suffix(".desktop").unwrap_or(id);
                // Translators: {app} is the identifier of an application.
                let message = gettext("The application {app} is not installed");
                choose_again(window, entry, rule, message.fill(&[("app", &name)]));
                return;
            }
            app
        }
        Some(RuleApplication::Command(command)) if is_rule_command(command) => None,
        _ => {
            choose_again(
                window,
                entry,
                rule,
                // Translators: {name} is a file name.
                gettext("The launch rule for {name} has no usable application")
                    .fill(&[("name", &entry.name.to_string_lossy())]),
            );
            return;
        }
    };
    if matches!(entry.location, Location::Archive { .. })
        || crate::archives::archive_open::only_through_copy(&entry.location)
    {
        crate::archives::archive_open::open_with_rule(window, entry, rule);
        return;
    }
    if let Some(app) = found {
        if let Some(message) = out_of_reach_message(&app, std::slice::from_ref(&entry.location)) {
            window.notify(Notice::new(message));
            return;
        }
        let locations = vec![entry.location.clone()];
        let paths = super::open_with::start_paths(&app, &locations);
        let name = app.display_name();
        super::slow_lookup::before_start(window, &name, paths, move |window| {
            let context = super::launch_context::for_widget(window);
            let weak = window.downgrade();
            let opened = app.clone();
            lcmd_gio::GioPlatform::launch_async(&app, &locations, Some(&context), move |result| {
                if let (Err(error), Some(window)) = (result, weak.upgrade()) {
                    window.notify(Notice::new(
                        // Translators: {app} is the name of an application, {error} the error message.
                        gettext("Could not open with {app}: {error}")
                            .fill(&[("app", &opened.display_name()), ("error", &error)]),
                    ));
                }
            });
        });
        return;
    }
    let command = rule.command.as_str();
    let Location::Local(path) = &entry.location else {
        window.notify(Notice::new(
            // Translators: {command} is a command line or the name of an application, {name} a file name.
            gettext("“{command}” can only open files on this computer, not {name}").fill(&[
                ("command", &command),
                ("name", &entry.name.to_string_lossy()),
            ]),
        ));
        return;
    };
    let line = command.to_owned();
    let file = path.clone();
    crate::panel::interactions::start_configured_command(
        window,
        command,
        path,
        move |window, error| {
            let program = crate::panel::interactions::split_command(&line);
            let program = program.first().map_or(file.as_path(), std::path::Path::new);
            let error = lcmd_core::platform::launch::failure_reason(&error, program);
            window.notify(Notice::new(
                // Translators: {command} is the command line typed by the user, {error} the system's error message.
                gettext("Could not run “{command}”: {error}")
                    .fill(&[("command", &line), ("error", &error)]),
            ));
        },
    );
}

/// A notice that says what is wrong with the rule's application and offers to
/// choose one; the choice is stored in the rule and opens the file.
fn choose_again(window: &LcmdWindow, entry: &Entry, rule: &LaunchRule, message: String) {
    let entry = entry.clone();
    let rule = rule.clone();
    window.notify(Notice::new(message).high().action(
        gettext("Choose application"),
        move |window| {
            let weak = window.downgrade();
            let entry = entry.clone();
            let rule = rule.clone();
            pick_application(window, window, &rule.clone(), move |picked| {
                let (Some(window), Some(picked)) = (weak.upgrade(), picked) else {
                    return;
                };
                let mut chosen = rule.clone();
                picked.store_in(&mut chosen);
                let mut rules = window.config_snapshot().programs.rules;
                if let Some(stored) = rules.iter_mut().find(|stored| **stored == rule) {
                    stored.clone_from(&chosen);
                    if let Err(error) = window.save_config_setting("programs.rules", &rules) {
                        window.show_setting_error(&error);
                    }
                }
                open(&window, &entry, &chosen);
            });
        },
    ));
}
