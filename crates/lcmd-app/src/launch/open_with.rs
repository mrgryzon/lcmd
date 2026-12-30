//! "Open with other application…": a chooser for files whose registered
//! applications are not the one wanted, or that have none.
//!
//! The dialog lists the applications registered for the content type first,
//! then every other installed application, filtered while typing. It also
//! takes a custom command line (the placeholder syntax of the file
//! associations in Preferences) and can remember the choice: for a specific
//! content type it becomes the system default, for a generic one (plain
//! `application/octet-stream`, extension-less text) a file association by
//! extension is added to lcmd's own configuration instead.
//!
//! In a Flatpak sandbox the host's applications cannot be listed and its
//! defaults cannot be set, so the desktop portal's own chooser is shown.
//!
//! The launch rules use the same dialog to pick the application of an "Open
//! with" rule ([`pick_application`]): nothing is opened or made a default, and
//! in a Flatpak sandbox only a custom command is offered.
//!
//! The decisions (ordering, filtering, default versus association, command
//! expansion) are pure functions at the top and tested without a display.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;

use crate::archives::archive_open::{Chosen, only_through_copy};
use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::platform::app_list::RegisteredCommand;
use lcmd_core::{
    AssociationConfig, BasicPlatform, Entry, LaunchRule, Location, Mask, PlatformServices as _,
    RuleApplication,
};
use libadwaita as adw;

use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// One application in the chooser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub id: String,
    pub name: String,
    /// Registered for the content type of the file.
    pub recommended: bool,
    /// The system's default for the type, where the system tells it (Windows).
    pub default: bool,
}

/// Recommended applications first, in the order given (duplicates dropped),
/// then the other applications sorted by name. An application listed in both
/// lists is only recommended. Applications without a display name (shell
/// items on Windows) are skipped.
pub(crate) fn order_candidates(
    registered: &[(String, String)],
    others: &[(String, String)],
) -> Vec<Candidate> {
    let mut result: Vec<Candidate> = Vec::new();
    for (id, name) in registered {
        if !name.trim().is_empty() && !result.iter().any(|candidate| &candidate.id == id) {
            result.push(Candidate {
                id: id.clone(),
                name: name.clone(),
                recommended: true,
                default: false,
            });
        }
    }
    let mut rest: Vec<Candidate> = Vec::new();
    for (id, name) in others {
        if !name.trim().is_empty()
            && !result.iter().any(|candidate| &candidate.id == id)
            && !rest.iter().any(|candidate| &candidate.id == id)
        {
            rest.push(Candidate {
                id: id.clone(),
                name: name.clone(),
                recommended: false,
                default: false,
            });
        }
    }
    rest.sort_by_cached_key(|candidate| (candidate.name.to_lowercase(), candidate.id.clone()));
    result.extend(rest);
    result
}

/// Whether an application name matches the text typed in the search entry:
/// every word of the query must occur in the name, ignoring case.
pub(crate) fn matches_filter(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    query
        .split_whitespace()
        .all(|word| name.contains(&word.to_lowercase()))
}

/// What "Always use" does for a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AlwaysUse {
    /// Make the application the system default for this content type.
    ContentType(String),
    /// Add a file association (lcmd's own configuration) for this mask.
    Association(String),
}

/// A content type that says little about the file: a default for it would
/// apply to unrelated files.
pub(crate) fn is_generic_type(content_type: &str, file_name: &str) -> bool {
    match content_type {
        "" | "application/octet-stream" | "application/x-zerosize" | "inode/x-empty" => true,
        // Real text files are fine; "plain text" is also what every unknown
        // extension-less file is guessed as.
        "text/plain" => extension_of(file_name).is_none(),
        _ => false,
    }
}

fn extension_of(file_name: &str) -> Option<&str> {
    let (stem, extension) = file_name.rsplit_once('.')?;
    (!stem.is_empty() && !extension.is_empty()).then_some(extension)
}

/// The association mask for a file: its extension (case-insensitive) or, for
/// a file without one, its exact name. `None` when the name cannot be written
/// as a mask that matches only it.
pub(crate) fn association_mask(file_name: &str) -> Option<String> {
    let mask = match extension_of(file_name) {
        Some(extension) => format!("(?i)*.{extension}"),
        None => file_name.to_owned(),
    };
    let parsed = Mask::parse(&mask).ok()?;
    let clean = !file_name.contains(['*', '?', '[', ']', ';', '|']);
    (clean && parsed.matches(file_name)).then_some(mask)
}

/// Whether an application can become the system's default for a type. Windows
/// lets only the user choose it, in its own settings.
const SETS_DEFAULTS: bool = !cfg!(windows);

/// Decides between a system default (`sets_defaults`: where lcmd can set one) and
/// a file association. A custom command can only be an association.
pub(crate) fn decide_always_use(
    content_type: &str,
    file_name: &str,
    custom_command: bool,
    sets_defaults: bool,
) -> Option<AlwaysUse> {
    if custom_command || !sets_defaults || is_generic_type(content_type, file_name) {
        association_mask(file_name).map(AlwaysUse::Association)
    } else {
        Some(AlwaysUse::ContentType(content_type.to_owned()))
    }
}

/// What a launch rule stores for its application: a desktop id (`app`) or a
/// command line (`command`), one of them empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Picked {
    pub app: String,
    pub command: String,
}

impl Picked {
    pub(crate) fn store_in(&self, rule: &mut LaunchRule) {
        rule.app.clone_from(&self.app);
        rule.command.clone_from(&self.command);
    }
}

/// What a rule keeps of the application `id` picked from the list: the id,
/// which survives updates. Windows applications may have no stable id: there
/// it is the command line, as for a file association.
pub(crate) fn picked_application(id: &str, commandline: Option<&str>, windows: bool) -> Picked {
    let command = commandline
        .filter(|_| windows)
        .and_then(|line| stored_command(line, true));
    match command {
        Some(command) => Picked {
            app: String::new(),
            command,
        },
        None => Picked {
            app: id.to_owned(),
            command: String::new(),
        },
    }
}

/// Whether a command line can be the command of a launch rule: it names a
/// program, and that program is not the file itself, which "Open with" never
/// runs.
pub(crate) fn is_rule_command(command: &str) -> bool {
    crate::panel::interactions::split_command(command)
        .first()
        .is_some_and(|program| !program.contains("%f") && !program.contains("{}"))
}

/// Why `app` is not started for `locations`: it takes files only, and one of
/// them is a remote file without a path on this computer.
pub(crate) fn out_of_reach_message(app: &gio::AppInfo, locations: &[Location]) -> Option<String> {
    let location = lcmd_gio::GioPlatform::out_of_reach(app, locations)?;
    let name = lcmd_core::location_name(location).map_or_else(
        || location.to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    Some(
        // Translators: {command} is a command line or the name of an application, {name} a file name.
        gettext("“{command}” can only open files on this computer, not {name}")
            .fill(&[("command", &app.display_name()), ("name", &name)]),
    )
}

/// The installed application with the desktop id `id`.
pub(crate) fn find_application(id: &str) -> Option<gio::AppInfo> {
    gio::AppInfo::all()
        .into_iter()
        .find(|app| app.id().is_some_and(|found| found == id))
}

/// A file name of the kind a rule's mask names (`*.md`), to recommend the
/// applications for it; `None` for any other mask.
pub(crate) fn sample_name(mask: &str) -> Option<String> {
    let mask = mask.trim();
    let mask = mask.strip_prefix("(?i)").unwrap_or(mask);
    let extension = mask.strip_prefix("*.")?;
    (!extension.is_empty() && !extension.contains(['*', '?', '[', ']', ';', '|', '/']))
        .then(|| format!("file.{extension}"))
}

/// Whether several files can be opened by one application: they share their
/// content type. Otherwise only the cursor file is opened.
pub(crate) fn share_content_type(types: &[String]) -> bool {
    types.windows(2).all(|pair| pair[0] == pair[1])
}

/// Expands a custom command for the files. `%f` or `{}` as an argument of its
/// own stands for all files at once; inside a longer argument it starts one
/// process per file; without a placeholder the files are appended.
pub(crate) fn command_invocations(command: &str, files: &[String]) -> Option<Vec<Vec<String>>> {
    let args = crate::panel::interactions::split_command(command);
    if args.is_empty() || files.is_empty() {
        return None;
    }
    let is_placeholder = |argument: &str| argument == "%f" || argument == "{}";
    let has_placeholder = |argument: &str| argument.contains("%f") || argument.contains("{}");
    if args.iter().any(|argument| is_placeholder(argument)) {
        let mut line = Vec::new();
        for argument in &args {
            if is_placeholder(argument) {
                line.extend(files.iter().cloned());
            } else {
                line.push(argument.clone());
            }
        }
        return Some(vec![line]);
    }
    if args.iter().any(|argument| has_placeholder(argument)) {
        return Some(
            files
                .iter()
                .map(|file| {
                    args.iter()
                        .map(|argument| {
                            crate::panel::interactions::fill_placeholders(argument, file.as_ref())
                                .to_string_lossy()
                                .into_owned()
                        })
                        .collect()
                })
                .collect(),
        );
    }
    let mut line = args;
    line.extend(files.iter().cloned());
    Some(vec![line])
}

/// The command an association or a launch rule keeps of an application's own
/// command line: the `Exec` line of a desktop entry, or what the registry of
/// Windows has.
fn stored_command(commandline: &str, windows: bool) -> Option<String> {
    if windows {
        RegisteredCommand::parse(commandline)?.association()
    } else {
        association_command(commandline)
    }
}

/// The command of a file association with `app`.
fn app_command(app: &gio::AppInfo) -> Option<String> {
    stored_command(&app.commandline()?.to_string_lossy(), cfg!(windows))
}

/// Turns the `Exec` line of a desktop entry into an association command: the
/// file codes become `%f`, the other field codes are dropped.
pub(crate) fn association_command(exec: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    for token in crate::panel::interactions::split_command(exec) {
        if token == "%i" {
            // "--icon %i": both parts go.
            if out.last().is_some_and(|last| last == "--icon") {
                out.pop();
            }
            continue;
        }
        let mut converted = String::new();
        let mut chars = token.chars();
        while let Some(character) = chars.next() {
            if character != '%' {
                converted.push(character);
                continue;
            }
            match chars.next() {
                Some('f' | 'F' | 'u' | 'U') => converted.push_str("%f"),
                Some('%') => converted.push('%'),
                _ => {}
            }
        }
        if converted.is_empty() && token.starts_with('%') {
            continue;
        }
        out.push(converted);
    }
    if out.is_empty() {
        return None;
    }
    Some(
        out.iter()
            .map(|argument| quote_argument(argument))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn quote_argument(argument: &str) -> String {
    let plain = !argument.is_empty()
        && !argument.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'));
    if plain {
        argument.to_owned()
    } else {
        format!(
            "\"{}\"",
            argument.replace('\\', "\\\\").replace('"', "\\\"")
        )
    }
}

/// Adds (or replaces) the association for `mask`, ahead of the others so that
/// it wins.
pub(crate) fn with_association(
    associations: &[AssociationConfig],
    mask: &str,
    command: &str,
) -> Vec<AssociationConfig> {
    let mut result = vec![AssociationConfig {
        mask: mask.to_owned(),
        command: command.to_owned(),
        ..AssociationConfig::default()
    }];
    result.extend(
        associations
            .iter()
            .filter(|association| association.mask != mask)
            .cloned(),
    );
    result
}

/// The content type of an entry as listed, or guessed from its name.
pub(crate) fn content_type_of(entry: &Entry) -> String {
    entry
        .content_type
        .clone()
        .filter(|content_type| !content_type.is_empty())
        .unwrap_or_else(|| {
            gio::content_type_guess(Some(&entry.name), None)
                .0
                .to_string()
        })
}

fn file_name_of(entry: &Entry) -> String {
    entry.name.to_string_lossy().into_owned()
}

fn notify(window: &LcmdWindow, message: &str) {
    window.notify(Notice::new(message));
}

#[cfg(test)]
thread_local! {
    /// The open chooser, for the GUI tests.
    pub(crate) static OPEN_CHOOSER: RefCell<Option<glib::WeakRef<adw::Dialog>>> =
        const { RefCell::new(None) };
}

/// What starting `app` with `locations` reaches: its program and the local
/// files.
pub(crate) fn start_paths(app: &gio::AppInfo, locations: &[Location]) -> Vec<PathBuf> {
    app.executable()
        .into_iter()
        .chain(locations.iter().filter_map(|location| match location {
            Location::Local(path) => Some(path.clone()),
            _ => None,
        }))
        .collect()
}

fn could_not_run(window: &LcmdWindow, command: &str, error: &str) {
    // Translators: {command} is the command line typed by the user, {error} the system's error message.
    notify(
        window,
        &gettext("Could not run “{command}”: {error}")
            .fill(&[("command", &command), ("error", &error)]),
    );
}

/// Starts each command line of `invocations`; false, saying why, when one
/// cannot be started.
fn run_invocations(window: &LcmdWindow, command: &str, invocations: Vec<Vec<String>>) -> bool {
    let context = crate::launch::launch_context::for_widget(window);
    for mut args in invocations {
        let program = args.remove(0);
        let mut process = Command::new(&program);
        lcmd_core::platform::host_env::restore_host_env(&mut process);
        crate::launch::launch_context::give_activation(&mut process, &context);
        process.args(args);
        let weak = window.downgrade();
        let line = command.to_owned();
        let failed_later = move |error: glib::Error| {
            if let Some(window) = weak.upgrade() {
                could_not_run(&window, &line, error.message());
            }
        };
        if let Err(error) = lcmd_gio::default_open::spawn_or_ask(&mut process, failed_later) {
            let error = lcmd_core::platform::launch::failure_reason(&error, program.as_ref());
            could_not_run(window, command, &error);
            return false;
        }
    }
    true
}

/// The files "Open with" is for: the marked ones when they share a content
/// type, else the one under the cursor. Folders are left out.
pub(crate) fn targets(window: &LcmdWindow) -> Vec<Arc<Entry>> {
    let side = window.active();
    let files = |entries: Vec<Arc<Entry>>| -> Vec<Arc<Entry>> {
        entries
            .into_iter()
            .filter(|entry| {
                !entry.is_dir_like()
                    && matches!(entry.location, Location::Local(_) | Location::Remote { .. })
                    // Opened through a temporary copy (Enter).
                    && !crate::plugins::places::is_place(&entry.location)
            })
            .collect()
    };
    let targets = files(window.operation_entries(side));
    let types: Vec<String> = targets.iter().map(|entry| content_type_of(entry)).collect();
    if share_content_type(&types) {
        return targets;
    }
    let cursor = files(window.panel(side).selected_entry().into_iter().collect());
    if cursor.is_empty() {
        targets.into_iter().take(1).collect()
    } else {
        cursor
    }
}

/// The command: opens the chooser for [`targets`].
pub(crate) fn open_chooser(window: &LcmdWindow) {
    let targets = targets(window);
    if targets.is_empty() {
        notify(
            window,
            &gettext("Select a file to choose an application for"),
        );
        return;
    }
    if BasicPlatform.capabilities().flatpak_sandbox {
        portal_chooser(window, &targets[0]);
        return;
    }
    present(window, window.upcast_ref(), Purpose::Open(&targets));
}

/// Opens the chooser for one file the default launch found no application for
/// (Enter on a type nothing is registered for). `entry` can be a local copy
/// extracted from an archive.
pub(crate) fn present_for(window: &LcmdWindow, entry: Arc<Entry>) {
    present(window, window.upcast_ref(), Purpose::Open(&[entry]));
}

/// The desktop portal's application chooser (Flatpak).
fn portal_chooser(window: &LcmdWindow, entry: &Entry) {
    if only_through_copy(&entry.location) {
        let chosen = Rc::new(|window: &LcmdWindow, copies: &[PathBuf]| {
            if let Some(path) = copies.first() {
                portal_launch(window, &gio::File::for_path(path));
            }
        });
        crate::archives::archive_open::open_chosen(window, vec![entry.clone()], chosen);
        return;
    }
    match &entry.location {
        Location::Local(path) => portal_launch(window, &gio::File::for_path(path)),
        Location::Remote { uri } => portal_launch(window, &lcmd_gio::file_for_uri(uri)),
        _ => {}
    }
}

fn portal_launch(window: &LcmdWindow, file: &gio::File) {
    let launcher = gtk::FileLauncher::new(Some(file));
    launcher.set_always_ask(true);
    let weak = window.downgrade();
    launcher.launch(Some(window), gio::Cancellable::NONE, move |result| {
        let Err(error) = result else { return };
        if error.matches(gtk::DialogError::Dismissed) {
            return;
        }
        if let Some(window) = weak.upgrade() {
            // Translators: {error} is the system's error message.
            notify(
                &window,
                &gettext("Could not open the file: {error}").fill(&[("error", &error)]),
            );
        }
    });
}

/// Opens those of `targets` that a program gets only as a temporary copy with
/// `chosen`, from their copies; returns the addresses of the others.
fn open_copies(window: &LcmdWindow, targets: &[Arc<Entry>], chosen: &Chosen) -> Vec<Location> {
    let (copied, others): (Vec<_>, Vec<_>) = targets
        .iter()
        .partition(|entry| only_through_copy(&entry.location));
    let copied = copied
        .into_iter()
        .map(|entry| Entry::clone(entry))
        .collect();
    crate::archives::archive_open::open_chosen(window, copied, chosen.clone());
    others.iter().map(|entry| entry.location.clone()).collect()
}

/// Starts `app` once for temporary copies, and then remembers it if `remember`
/// says so.
fn start_copy(app: gio::AppInfo, remember: Option<AlwaysUse>) -> Chosen {
    Rc::new(move |window: &LcmdWindow, copies: &[PathBuf]| {
        let locations: Vec<Location> = copies.iter().map(Location::local).collect();
        let paths = start_paths(&app, &locations);
        let (app, remember) = (app.clone(), remember.clone());
        let name = app.display_name();
        super::slow_lookup::before_start(window, &name, paths, move |window| {
            let weak = window.downgrade();
            let opened = app.clone();
            lcmd_gio::GioPlatform::launch_async(
                &app,
                &locations,
                Some(&crate::launch::launch_context::for_widget(window)),
                move |result| {
                    let Some(window) = weak.upgrade() else {
                        return;
                    };
                    if let Err(error) = result {
                        // Translators: {app} is an application name, {error} the system's error message.
                        notify(
                            &window,
                            &gettext("Could not open with {app}: {error}")
                                .fill(&[("app", &opened.display_name()), ("error", &error)]),
                        );
                    } else if let Some(remember) = remember {
                        Chooser::remember_app(&window, &opened, &remember);
                    }
                },
            );
        });
    })
}

/// Takes what [`pick_application`] picked; `None` when it was cancelled.
type OnPick = Box<dyn FnOnce(Option<Picked>)>;

/// What the dialog is opened for.
enum Purpose<'a> {
    /// Open these files.
    Open(&'a [Arc<Entry>]),
    /// Pick the application of a launch rule.
    Pick(&'a LaunchRule, OnPick),
}

/// Opens the chooser over `parent` for the application of `rule`, without
/// opening anything or changing a default.
pub(crate) fn pick_application(
    window: &LcmdWindow,
    parent: &impl IsA<gtk::Widget>,
    rule: &LaunchRule,
    done: impl FnOnce(Option<Picked>) + 'static,
) {
    present(
        window,
        parent.upcast_ref(),
        Purpose::Pick(rule, Box::new(done)),
    );
}

/// What the dialog will launch.
enum Choice {
    App(usize),
    Custom(String),
}

struct Chooser {
    window: glib::WeakRef<LcmdWindow>,
    dialog: glib::WeakRef<adw::Dialog>,
    search: glib::WeakRef<gtk::SearchEntry>,
    list: glib::WeakRef<gtk::ListBox>,
    custom: glib::WeakRef<adw::EntryRow>,
    always: glib::WeakRef<adw::SwitchRow>,
    open: glib::WeakRef<gtk::Button>,
    targets: Vec<Arc<Entry>>,
    content_type: String,
    file_name: String,
    apps: Vec<(Candidate, gio::AppInfo)>,
    query: Rc<RefCell<String>>,
    /// Picking for a launch rule: who gets the choice (until it is given).
    pick: Option<RefCell<Option<OnPick>>>,
    /// Set while the chooser changes widgets itself.
    updating: Cell<bool>,
}

#[allow(clippy::too_many_lines)]
fn present(window: &LcmdWindow, parent: &gtk::Widget, purpose: Purpose) {
    let (targets, rule, on_pick) = match purpose {
        Purpose::Open(targets) => (targets, None, None),
        Purpose::Pick(rule, on_pick) => (&[][..], Some(rule), Some(on_pick)),
    };
    let picking = rule.is_some();
    let first = targets.first();
    let sample = rule.and_then(|rule| sample_name(&rule.mask));
    let content_type = match (first, &sample) {
        (Some(first), _) => content_type_of(first),
        (None, Some(sample)) => gio::content_type_guess(Some(sample), None).0.to_string(),
        (None, None) => String::new(),
    };
    // Flatpak cannot list the host's applications.
    let listed = !(picking && BasicPlatform.capabilities().flatpak_sandbox);
    let (registered, others) = if !listed {
        (Vec::new(), Vec::new())
    } else if content_type.is_empty() {
        // Nothing is known about the files of this rule: recommend none.
        let (_, others) = lcmd_gio::GioPlatform::chooser_apps("application/octet-stream");
        (Vec::new(), others)
    } else {
        lcmd_gio::GioPlatform::chooser_apps(&content_type)
    };
    let describe = |apps: &[lcmd_gio::NamedApp]| -> Vec<(String, String)> {
        apps.iter()
            .filter_map(|app| Some((app.app.id()?.to_string(), app.name.clone())))
            .collect()
    };
    let ordered = order_candidates(&describe(&registered), &describe(&others));
    let apps: Vec<(Candidate, gio::AppInfo)> = ordered
        .into_iter()
        .filter_map(|mut candidate| {
            let named = registered
                .iter()
                .chain(others.iter())
                .find(|app| app.app.id().is_some_and(|id| id.as_str() == candidate.id))?;
            candidate.default = named.default;
            Some((candidate, named.app.clone()))
        })
        .collect();
    let locations: Vec<Location> = targets.iter().map(|entry| entry.location.clone()).collect();
    let local = locations
        .iter()
        .all(|location| matches!(location, Location::Local(_)));

    let dialog = adw::Dialog::new();
    dialog.set_title(&if picking {
        gettext("Choose application")
    } else if let [first] = targets {
        // Translators: title of the application chooser; {name} is a file name.
        gettext("Open “{name}” with").fill(&[("name", &file_name_of(first))])
    } else {
        ngettext(
            "Open 1 file with",
            "Open {n} files with",
            targets.len() as u64,
        )
    });
    dialog.set_content_width(crate::dialogs::dialog_defaults::FORM_WIDTH);
    dialog.set_content_height(if listed { 620 } else { -1 });

    let header = adw::HeaderBar::new();
    header.set_show_start_title_buttons(false);
    header.set_show_end_title_buttons(false);
    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    header.pack_start(&cancel);
    let open = gtk::Button::with_mnemonic(&if picking {
        gettext("_Select")
    } else {
        gettext("_Open")
    });
    open.add_css_class("suggested-action");
    open.set_widget_name("open-with-open");
    open.set_sensitive(false);
    header.pack_end(&open);

    let search = gtk::SearchEntry::new();
    search.set_widget_name("open-with-search");
    search.set_placeholder_text(Some(&gettext("Search applications")));
    search.set_hexpand(true);
    search.update_property(&[gtk::accessible::Property::Label(&gettext(
        "Search applications",
    ))]);

    let list = gtk::ListBox::new();
    list.set_widget_name("open-with-list");
    // Picking for a rule with a command starts with no application selected,
    // which "browse" does not allow.
    list.set_selection_mode(if picking {
        gtk::SelectionMode::Single
    } else {
        gtk::SelectionMode::Browse
    });
    list.add_css_class("boxed-list");
    list.set_activate_on_single_click(false);
    crate::a11y::label(&list, &gettext("Applications"));
    for (candidate, app) in &apps {
        let row = adw::ActionRow::new();
        row.set_title(&glib::markup_escape_text(&candidate.name));
        row.set_activatable(true);
        if candidate.default {
            row.set_subtitle(&gettext("Default application"));
        }
        let icon = gtk::Image::new();
        icon.set_pixel_size(32);
        crate::appearance::kept_icons::show(
            &icon,
            &app.icon().unwrap_or_else(|| {
                gio::ThemedIcon::new("application-x-executable-symbolic").upcast()
            }),
        );
        row.add_prefix(&icon);
        list.append(&row);
    }
    let query = Rc::new(RefCell::new(String::new()));
    {
        let names: Vec<String> = apps.iter().map(|(c, _)| c.name.clone()).collect();
        let query = query.clone();
        list.set_filter_func(move |row| {
            usize::try_from(row.index())
                .ok()
                .and_then(|index| names.get(index))
                .is_some_and(|name| matches_filter(name, &query.borrow()))
        });
        let recommended: Vec<bool> = apps.iter().map(|(c, _)| c.recommended).collect();
        list.set_header_func(move |row, before| {
            let index = usize::try_from(row.index()).unwrap_or(0);
            let mine = recommended.get(index).copied().unwrap_or(false);
            let previous = before.and_then(|before| {
                usize::try_from(before.index())
                    .ok()
                    .and_then(|index| recommended.get(index).copied())
            });
            if previous == Some(mine) {
                row.set_header(None::<&gtk::Widget>);
                return;
            }
            let heading = gtk::Label::new(Some(&if mine {
                // Translators: heading above the applications registered for this kind of file.
                gettext("Recommended")
            } else {
                // Translators: heading above the remaining installed applications.
                gettext("Other applications")
            }));
            heading.add_css_class("heading");
            heading.set_xalign(0.0);
            heading.set_margin_top(12);
            heading.set_margin_bottom(6);
            row.set_header(Some(&heading));
        });
    }
    let empty = adw::StatusPage::new();
    empty.set_title(&gettext("No applications found"));
    empty.set_icon_name(Some("system-search-symbolic"));
    empty.set_visible(false);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_min_content_height(220);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list_box.append(&list);
    list_box.append(&empty);
    scroll.set_child(Some(&list_box));

    let options = gtk::ListBox::new();
    options.set_selection_mode(gtk::SelectionMode::None);
    options.add_css_class("boxed-list");
    let custom = adw::EntryRow::new();
    custom.set_widget_name("open-with-custom");
    // Translators: keep "%f"; it is the placeholder for the files in the command.
    custom.set_title(&gettext("Custom command (%f stands for the files)"));
    custom.set_visible(local);
    options.append(&custom);
    let always = adw::SwitchRow::new();
    always.set_widget_name("open-with-always");
    always.set_title(&gettext("Always use this application"));
    options.append(&always);
    always.set_visible(!picking);
    if let Some(command) = rule.and_then(|rule| match rule.application() {
        Some(RuleApplication::Command(command)) => Some(command),
        _ => None,
    }) {
        custom.set_text(command);
    }

    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.add_css_class("dialog-content");
    body.append(&search);
    body.append(&scroll);
    if !listed {
        let note = gtk::Label::new(Some(&gettext(
            "The applications of the system cannot be listed in the Flatpak sandbox. A \
             command can only start programs inside the sandbox.",
        )));
        note.set_wrap(true);
        note.set_xalign(0.0);
        body.append(&note);
        search.set_visible(false);
        scroll.set_visible(false);
    }
    body.append(&options);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&body));
    dialog.set_child(Some(&view));
    if listed {
        dialog.set_focus(Some(&search));
    } else {
        dialog.set_focus(Some(&custom));
    }
    search.set_key_capture_widget(Some(&list));

    let chooser = Rc::new(Chooser {
        window: window.downgrade(),
        dialog: dialog.downgrade(),
        search: search.downgrade(),
        list: list.downgrade(),
        custom: custom.downgrade(),
        always: always.downgrade(),
        open: open.downgrade(),
        targets: targets.to_vec(),
        content_type,
        file_name: first.map(|first| file_name_of(first)).unwrap_or_default(),
        apps,
        query,
        pick: on_pick.map(|on_pick| RefCell::new(Some(on_pick))),
        updating: Cell::new(false),
    });
    chooser.refresh();
    chooser.select_first_visible();
    // The application the rule has now is the one selected.
    if let Some(RuleApplication::Desktop(id)) = rule.and_then(LaunchRule::application)
        && let Some(row) = chooser
            .apps
            .iter()
            .position(|(candidate, _)| candidate.id == id)
            .and_then(|index| i32::try_from(index).ok())
            .and_then(|index| list.row_at_index(index))
    {
        list.select_row(Some(&row));
    }
    // A rule with a command keeps it: no application is selected until one is
    // searched for or clicked.
    if let Some(RuleApplication::Command(_)) = rule.and_then(LaunchRule::application) {
        list.unselect_all();
        chooser.refresh();
    }

    // Keep the chooser alive exactly as long as the dialog.
    let keep = chooser.clone();
    dialog.connect_closed(move |_| {
        #[cfg(test)]
        OPEN_CHOOSER.with(|slot| slot.borrow_mut().take());
        keep.picked(None);
    });

    let weak = Rc::downgrade(&chooser);
    let empty_page = empty.clone();
    let scroll_list = list.clone();
    search.connect_search_changed(move |search| {
        let Some(chooser) = weak.upgrade() else {
            return;
        };
        chooser.query.replace(search.text().to_string());
        scroll_list.invalidate_filter();
        scroll_list.invalidate_headers();
        chooser.select_first_visible();
        empty_page.set_visible(chooser.first_visible().is_none());
    });
    let weak = Rc::downgrade(&chooser);
    search.connect_activate(move |_| {
        if let Some(chooser) = weak.upgrade() {
            chooser.accept_app();
        }
    });
    // Down moves into the list, Up from its first row back to the entry.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&chooser);
    keys.connect_key_pressed(move |controller, key, _, _| {
        // The first Escape clears the text; with none left it closes.
        if key == gtk::gdk::Key::Escape
            && let Some(search) = controller.widget().and_downcast::<gtk::SearchEntry>()
        {
            if search.text().is_empty() {
                if let Some(chooser) = weak.upgrade() {
                    chooser.close();
                }
            } else {
                search.set_text("");
            }
            return glib::Propagation::Stop;
        }
        if key == gtk::gdk::Key::Down
            && let Some(chooser) = weak.upgrade()
            && let Some(list) = chooser.list.upgrade()
            && let Some(row) = list.selected_row().or_else(|| chooser.first_visible())
        {
            row.grab_focus();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    search.add_controller(keys);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&chooser);
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Up
            && let Some(chooser) = weak.upgrade()
            && let Some(list) = chooser.list.upgrade()
            && let Some(selected) = list.selected_row()
            && chooser
                .first_visible()
                .is_some_and(|first| first.index() == selected.index())
            && let Some(search) = chooser.search.upgrade()
        {
            search.grab_focus();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    list.add_controller(keys);

    let weak = Rc::downgrade(&chooser);
    list.connect_row_selected(move |_, _| {
        if let Some(chooser) = weak.upgrade() {
            chooser.refresh();
        }
    });
    let weak = Rc::downgrade(&chooser);
    list.connect_row_activated(move |_, row| {
        if let Some(chooser) = weak.upgrade() {
            chooser.perform(&Choice::App(usize::try_from(row.index()).unwrap_or(0)));
        }
    });
    let weak = Rc::downgrade(&chooser);
    custom.connect_changed(move |_| {
        if let Some(chooser) = weak.upgrade() {
            chooser.refresh();
        }
    });
    let weak = Rc::downgrade(&chooser);
    custom.connect_entry_activated(move |_| {
        if let Some(chooser) = weak.upgrade()
            && let Some(choice) = chooser.custom_choice()
        {
            chooser.perform(&choice);
        }
    });
    let weak = Rc::downgrade(&chooser);
    open.connect_clicked(move |_| {
        if let Some(chooser) = weak.upgrade()
            && let Some(choice) = chooser.current_choice()
        {
            chooser.perform(&choice);
        }
    });
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    // The custom row's focus decides what "Open" launches.
    let weak = Rc::downgrade(&chooser);
    dialog.connect_notify_local(Some("focus-widget"), move |_, _| {
        if let Some(chooser) = weak.upgrade() {
            chooser.refresh();
        }
    });

    #[cfg(test)]
    OPEN_CHOOSER.with(|slot| *slot.borrow_mut() = Some(dialog.downgrade()));
    dialog.present(Some(parent));
}

impl Chooser {
    fn first_visible(&self) -> Option<gtk::ListBoxRow> {
        let list = self.list.upgrade()?;
        let mut index = 0;
        while let Some(row) = list.row_at_index(index) {
            if self.row_matches(&row) {
                return Some(row);
            }
            index += 1;
        }
        None
    }

    fn row_matches(&self, row: &gtk::ListBoxRow) -> bool {
        usize::try_from(row.index())
            .ok()
            .and_then(|index| self.apps.get(index))
            .is_some_and(|(candidate, _)| matches_filter(&candidate.name, &self.query.borrow()))
    }

    fn select_first_visible(&self) {
        let Some(list) = self.list.upgrade() else {
            return;
        };
        self.updating.set(true);
        match self.first_visible() {
            Some(row) => list.select_row(Some(&row)),
            None => list.unselect_all(),
        }
        self.updating.set(false);
        self.refresh();
    }

    fn custom_text(&self) -> String {
        self.custom
            .upgrade()
            .map(|custom| custom.text().trim().to_owned())
            .unwrap_or_default()
    }

    fn custom_choice(&self) -> Option<Choice> {
        let text = self.custom_text();
        let usable = !text.is_empty() && (self.pick.is_none() || is_rule_command(&text));
        usable.then_some(Choice::Custom(text))
    }

    fn custom_has_focus(&self) -> bool {
        let (Some(dialog), Some(custom)) = (self.dialog.upgrade(), self.custom.upgrade()) else {
            return false;
        };
        dialog.focus().is_some_and(|focus| {
            focus.is_ancestor(&custom) || focus == *custom.upcast_ref::<gtk::Widget>()
        })
    }

    fn selected_app(&self) -> Option<usize> {
        let row = self.list.upgrade()?.selected_row()?;
        let index = usize::try_from(row.index()).ok()?;
        (self.row_matches(&row) && index < self.apps.len()).then_some(index)
    }

    /// What the Open button launches: the custom command while it is being
    /// edited, otherwise the selected application.
    fn current_choice(&self) -> Option<Choice> {
        if self.custom_has_focus()
            && let Some(choice) = self.custom_choice()
        {
            return Some(choice);
        }
        self.selected_app()
            .map(Choice::App)
            .or_else(|| self.custom_choice())
    }

    fn accept_app(&self) {
        if let Some(index) = self.selected_app() {
            self.perform(&Choice::App(index));
        }
    }

    /// Updates the Open button and the "Always use" explanation.
    fn refresh(&self) {
        if self.updating.get() {
            return;
        }
        let choice = self.current_choice();
        if let Some(open) = self.open.upgrade() {
            open.set_sensitive(choice.is_some());
        }
        let Some(always) = self.always.upgrade() else {
            return;
        };
        let custom = matches!(choice, Some(Choice::Custom(_)));
        match self.always_use(choice.as_ref()) {
            Ok(AlwaysUse::ContentType(content_type)) => {
                always.set_sensitive(true);
                // Translators: {type} is a file type description such as "PNG image".
                always.set_subtitle(&gettext("Make it the default for {type} files").fill(&[(
                    "type",
                    &glib::markup_escape_text(&crate::file_types::of_files(&content_type)),
                )]));
            }
            Ok(AlwaysUse::Association(mask)) => {
                always.set_sensitive(true);
                let mask = glib::markup_escape_text(mask.trim_start_matches("(?i)"));
                always.set_subtitle(&if custom {
                    // Translators: {mask} is a file name pattern such as "*.txt".
                    gettext(
                        "A custom command is added to the file associations in Preferences for {mask}",
                    )
                    .fill(&[("mask", &mask)])
                } else if !SETS_DEFAULTS {
                    // Translators: "It" is the chosen application; {mask} is a file name pattern such as "*.txt".
                    gettext("It is added to the file associations in Preferences for {mask}")
                        .fill(&[("mask", &mask)])
                } else {
                    // Translators: {mask} is a file name pattern such as "*.txt".
                    gettext(
                        "This kind of file has no specific type, so it is added to the file associations in Preferences for {mask}",
                    )
                    .fill(&[("mask", &mask)])
                });
            }
            Err(reason) => {
                always.set_sensitive(false);
                always.set_active(false);
                always.set_subtitle(&reason);
            }
        }
    }

    /// What "Always use" does with `choice`, or why it can do nothing.
    fn always_use(&self, choice: Option<&Choice>) -> Result<AlwaysUse, String> {
        let custom = matches!(choice, Some(Choice::Custom(_)));
        let remembered =
            decide_always_use(&self.content_type, &self.file_name, custom, SETS_DEFAULTS)
                .ok_or_else(|| gettext("Not available for this file name"))?;
        // An association is a command, and a Store application has none.
        if matches!(remembered, AlwaysUse::Association(_))
            && let Some(Choice::App(index)) = choice
            && let Some((_, app)) = self.apps.get(*index)
            && app_command(app).is_none()
        {
            return Err(gettext("Not available for this application"));
        }
        Ok(remembered)
    }

    /// Hands the choice to the launch rule that asked, once.
    fn picked(&self, choice: Option<Picked>) {
        let done = self.pick.as_ref().and_then(|pick| pick.borrow_mut().take());
        if let Some(done) = done {
            done(choice);
        }
    }

    fn perform(&self, choice: &Choice) {
        if self.pick.is_some() {
            let picked = match choice {
                Choice::App(index) => self.apps.get(*index).map(|(candidate, app)| {
                    let line = app.commandline();
                    picked_application(
                        &candidate.id,
                        line.as_deref()
                            .map(|line| line.to_string_lossy())
                            .as_deref(),
                        cfg!(windows),
                    )
                }),
                Choice::Custom(command) => Some(Picked {
                    app: String::new(),
                    command: command.clone(),
                }),
            };
            // Given before the dialog closes, which would count as cancelled.
            self.picked(picked);
            self.close();
            return;
        }
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let always = self.always.upgrade().is_some_and(|row| row.is_active());
        let remember = always.then(|| self.always_use(Some(choice)).ok()).flatten();
        match choice {
            Choice::App(index) => {
                let Some((_, app)) = self.apps.get(*index) else {
                    return;
                };
                let locations = open_copies(
                    &window,
                    &self.targets,
                    &start_copy(app.clone(), remember.clone()),
                );
                if locations.is_empty() {
                } else if let Some(message) = out_of_reach_message(app, &locations) {
                    notify(&window, &message);
                } else {
                    let app = app.clone();
                    let paths = start_paths(&app, &locations);
                    let name = app.display_name();
                    super::slow_lookup::before_start(&window, &name, paths, move |window| {
                        let weak = window.downgrade();
                        let opened = app.clone();
                        lcmd_gio::GioPlatform::launch_async(
                            &app,
                            &locations,
                            Some(&crate::launch::launch_context::for_widget(window)),
                            move |result| {
                                let Some(window) = weak.upgrade() else {
                                    return;
                                };
                                if let Err(error) = result {
                                    // Translators: {app} is an application name, {error} the system's error message.
                                    notify(
                                        &window,
                                        &gettext("Could not open with {app}: {error}").fill(&[
                                            ("app", &opened.display_name()),
                                            ("error", &error),
                                        ]),
                                    );
                                } else if let Some(remember) = remember {
                                    Self::remember_app(&window, &opened, &remember);
                                }
                            },
                        );
                    });
                }
            }
            Choice::Custom(command) => self.run_custom(&window, command, remember),
        }
        self.close();
    }

    /// Closes the dialog. The focus stays where it is: on Windows
    /// `window/ime_focus.rs` ends the input method of the search entry, which
    /// is also active while the list has the focus.
    fn close(&self) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.close();
        }
    }

    /// Starts the typed command once its programs and the files answer, and
    /// then remembers it if `remember` says so.
    fn run_custom(&self, window: &LcmdWindow, command: &str, remember: Option<AlwaysUse>) {
        let files: Vec<String> = self
            .targets
            .iter()
            .filter_map(|entry| match &entry.location {
                Location::Local(path) => Some(path.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        let Some(invocations) = command_invocations(command, &files) else {
            notify(window, &gettext("The command is empty"));
            return;
        };
        let paths = invocations
            .iter()
            .filter_map(|args| args.first())
            .chain(&files)
            .map(PathBuf::from)
            .collect();
        let command = command.to_owned();
        super::slow_lookup::before_start(window, &command.clone(), paths, move |window| {
            if run_invocations(window, &command, invocations)
                && let Some(AlwaysUse::Association(mask)) = remember
            {
                add_association(window, &mask, &command);
            }
        });
    }

    fn remember_app(window: &LcmdWindow, app: &gio::AppInfo, remember: &AlwaysUse) {
        match remember {
            AlwaysUse::ContentType(content_type) => {
                let description = crate::file_types::of_files(content_type);
                match app.set_as_default_for_type(content_type) {
                    // Translators: {app} is an application name, {type} a file type description such as "PNG image".
                    Ok(()) => notify(
                        window,
                        &gettext("{app} is now the default for {type} files")
                            .fill(&[("app", &app.display_name()), ("type", &description)]),
                    ),
                    // Translators: {app} is an application name, {type} a file type description such as "PNG image", {error} the system's error message.
                    Err(error) => notify(
                        window,
                        &gettext("Could not make {app} the default for {type} files: {error}")
                            .fill(&[
                                ("app", &app.display_name()),
                                ("type", &description),
                                ("error", &error),
                            ]),
                    ),
                }
            }
            AlwaysUse::Association(mask) => {
                match app_command(app) {
                    Some(command) => add_association(window, mask, &command),
                    // Translators: {app} is an application name.
                    None => notify(
                        window,
                        &gettext("{app} cannot be added as a file association")
                            .fill(&[("app", &app.display_name())]),
                    ),
                }
            }
        }
    }
}

fn add_association(window: &LcmdWindow, mask: &str, command: &str) {
    let associations = with_association(&window.config_snapshot().associations, mask, command);
    match window.save_config_setting("associations", &associations) {
        // Translators: {mask} is a file name pattern such as "*.txt".
        Ok(()) => notify(
            window,
            &gettext("Files matching {mask} now open with this application")
                .fill(&[("mask", &mask.trim_start_matches("(?i)"))]),
        ),
        // Translators: {error} is the system's error message.
        Err(error) => notify(
            window,
            &gettext("Could not save the association: {error}").fill(&[("error", &error)]),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(id, name)| ((*id).to_owned(), (*name).to_owned()))
            .collect()
    }

    #[test]
    fn recommended_apps_come_first_and_the_rest_sorted_without_duplicates() {
        let ordered = order_candidates(
            &pairs(&[
                ("b.desktop", "Bravo"),
                ("a.desktop", "Alpha"),
                ("b.desktop", "Bravo"),
            ]),
            &pairs(&[
                ("z.desktop", "zed"),
                ("a.desktop", "Alpha"),
                ("c.desktop", "Charlie"),
                ("y.desktop", "Yankee"),
                ("c.desktop", "Charlie"),
            ]),
        );
        let ids: Vec<_> = ordered.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "b.desktop",
                "a.desktop",
                "c.desktop",
                "y.desktop",
                "z.desktop"
            ]
        );
        let recommended: Vec<_> = ordered.iter().map(|c| c.recommended).collect();
        assert_eq!(recommended, [true, true, false, false, false]);
    }

    #[test]
    fn no_registered_apps_lists_all_others() {
        let ordered = order_candidates(&[], &pairs(&[("b", "B"), ("a", "a")]));
        assert_eq!(ordered.len(), 2);
        assert!(ordered.iter().all(|c| !c.recommended));
        assert_eq!(ordered[0].id, "a");
    }

    #[test]
    fn applications_without_a_name_are_skipped() {
        let ordered = order_candidates(
            &pairs(&[("r", ""), ("s", "Shown")]),
            &pairs(&[("x", ""), ("y", "  "), ("z", "Zed")]),
        );
        let ids: Vec<_> = ordered.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["s", "z"]);
    }

    #[test]
    fn filter_needs_every_word_ignoring_case() {
        assert!(matches_filter("GNU Image Manipulation", ""));
        assert!(matches_filter("GNU Image Manipulation", "image gnu"));
        assert!(matches_filter("GNU Image Manipulation", "  MANIP "));
        assert!(!matches_filter("GNU Image Manipulation", "image video"));
    }

    #[test]
    fn specific_types_become_defaults_and_generic_ones_associations() {
        assert_eq!(
            decide_always_use("image/png", "a.png", false, true),
            Some(AlwaysUse::ContentType("image/png".into()))
        );
        assert_eq!(
            decide_always_use("text/plain", "notes.txt", false, true),
            Some(AlwaysUse::ContentType("text/plain".into()))
        );
        assert_eq!(
            decide_always_use("application/octet-stream", "dump.XYZ", false, true),
            Some(AlwaysUse::Association("(?i)*.XYZ".into()))
        );
        assert_eq!(
            decide_always_use("text/plain", "README", false, true),
            Some(AlwaysUse::Association("README".into()))
        );
        assert_eq!(
            decide_always_use("image/png", "a.png", true, true),
            Some(AlwaysUse::Association("(?i)*.png".into()))
        );
        // A hidden file without extension is matched by its whole name.
        assert_eq!(
            decide_always_use("application/octet-stream", ".config", false, true),
            Some(AlwaysUse::Association(".config".into()))
        );
        assert_eq!(
            decide_always_use("application/octet-stream", "a;b", false, true),
            None
        );
        // Where lcmd cannot set defaults, its own association remembers it.
        assert_eq!(
            decide_always_use("image/png", "a.png", false, false),
            Some(AlwaysUse::Association("(?i)*.png".into()))
        );
        assert_eq!(decide_always_use("", "a[1]", false, true), None);
    }

    #[test]
    fn association_masks_match_only_the_file_kind() {
        let mask = Mask::parse(&association_mask("Photo.JPG").unwrap()).unwrap();
        assert!(mask.matches("other.jpg"));
        assert!(!mask.matches("other.png"));
    }

    #[test]
    fn a_rule_keeps_the_id_and_on_windows_the_command() {
        let id = picked_application("a.desktop", Some("viewer %U"), false);
        assert_eq!((id.app.as_str(), id.command.as_str()), ("a.desktop", ""));
        let line = picked_application("x", Some(r"C:\My Apps\viewer.exe /v %1"), true);
        assert_eq!(line.app, "");
        assert_eq!(line.command, r#""C:\My Apps\viewer.exe" /v %f"#);
        assert_eq!(picked_application("x", None, true).app, "x");
    }

    #[test]
    fn a_rule_command_never_runs_the_file() {
        assert!(is_rule_command("view %f"));
        assert!(is_rule_command("\"/opt/my viewer/view\" --file={}"));
        assert!(!is_rule_command(""));
        assert!(!is_rule_command("%f"));
        assert!(!is_rule_command("{} --help"));
    }

    #[test]
    fn a_simple_extension_mask_names_a_sample_file() {
        assert_eq!(sample_name("*.md").as_deref(), Some("file.md"));
        assert_eq!(sample_name("(?i)*.tar.gz").as_deref(), Some("file.tar.gz"));
        for mask in ["", "*", "*.m?", "notes*", "*.a;*.b"] {
            assert_eq!(sample_name(mask), None, "{mask}");
        }
    }

    #[test]
    fn marked_files_need_one_shared_type() {
        let types = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(share_content_type(&types(&["a/b", "a/b", "a/b"])));
        assert!(share_content_type(&types(&["a/b"])));
        assert!(!share_content_type(&types(&["a/b", "a/b", "c/d"])));
    }

    #[test]
    fn custom_commands_expand_the_files() {
        let files = vec!["/a b.txt".to_owned(), "/c.txt".to_owned()];
        assert_eq!(
            command_invocations("viewer --new %f", &files).unwrap(),
            [["viewer", "--new", "/a b.txt", "/c.txt"]]
        );
        assert_eq!(
            command_invocations("viewer --file={}", &files).unwrap(),
            [["viewer", "--file=/a b.txt"], ["viewer", "--file=/c.txt"]]
        );
        assert_eq!(
            command_invocations("viewer", &files).unwrap(),
            [["viewer", "/a b.txt", "/c.txt"]]
        );
        assert!(command_invocations("  ", &files).is_none());
        assert!(command_invocations("viewer", &[]).is_none());
    }

    #[test]
    fn desktop_exec_lines_become_association_commands() {
        assert_eq!(
            association_command("/usr/bin/gimp-2.10 %U").as_deref(),
            Some("/usr/bin/gimp-2.10 %f")
        );
        assert_eq!(
            association_command("env FOO=1 app --icon %i -o %F %k").as_deref(),
            Some("env FOO=1 app -o %f")
        );
        assert_eq!(
            association_command("\"/opt/My App/run\" --name=100%% %f").as_deref(),
            Some("\"/opt/My App/run\" --name=100% %f")
        );
        assert_eq!(association_command("%U"), Some("%f".to_owned()));
        assert_eq!(association_command(""), None);
    }

    #[test]
    fn a_new_association_replaces_the_same_mask_and_goes_first() {
        let existing = vec![
            AssociationConfig {
                mask: "*.a".into(),
                command: "one".into(),
                ..AssociationConfig::default()
            },
            AssociationConfig {
                mask: "*.b".into(),
                command: "two".into(),
                ..AssociationConfig::default()
            },
        ];
        let updated = with_association(&existing, "*.b", "three");
        let summary: Vec<_> = updated
            .iter()
            .map(|a| (a.mask.as_str(), a.command.as_str()))
            .collect();
        assert_eq!(summary, [("*.b", "three"), ("*.a", "one")]);
    }
}
