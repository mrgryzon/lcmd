//! The multi-rename tool: a list of steps (masks, search and replace, case,
//! counter), an optional Rhai script, saved presets and scripts, an ordered
//! item list with a live preview, apply and undo.
//!
//! The preview is the main area (`multi_rename_preview.rs`); the masks and
//! search and replace are a compact bar above it, and the window's keys are
//! commands (`multi_rename_keys.rs`).
//!
//! The engine lives in `lcmd_core::rename` (see `docs/MULTI_RENAME.md`); this
//! module only edits a [`RenamePipeline`], shows the [`RenamePlan`] it
//! produces and has the operations controller, which owns the rename log, run it
//! as a job. It is hosted as a page of the main window or, by setting, in a
//! window of its own.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::n_;
use lcmd_core::removal;
use lcmd_core::rename::order::{self, OrderKey};
use lcmd_core::rename::{MediaCache, read_media_batch};
use lcmd_core::{
    CancelToken, DEFAULT_PRESET_NAME, Entry, EntryKind, ExtensionMode, Location, MaskPart,
    PipelineError, RenameCase, RenameCounter, RenamePipeline, RenamePlan, RenameSpec,
    SearchReplace, VfsRegistry,
};
use libadwaita as adw;

use super::multi_rename_preview::{Preview, RowState, RowView, Show};
use crate::i18n::{Fill, gettext, ngettext};
use crate::operations::{RenameDone, RenameEnd, RenameOutcome};
use crate::plugins::fields::{self, Waiting};
use crate::window::LcmdWindow;
use crate::window::removal::accept_undo_key_or;

/// Id of the in-window page.
pub(crate) const PAGE_ID: &str = "multi-rename";

/// Wait after the last edit before the preview is rebuilt.
const PREVIEW_DELAY: Duration = Duration::from_millis(120);

/// How often the status line follows the reading of photo, music and video
/// details.
const READING_TICK: Duration = Duration::from_millis(100);

/// The preview is built on a worker thread. Up to this many items it is waited for,
/// so that it does not flicker, but no longer than [`grace`]: the disk may not answer.
const ASYNC_ABOVE: usize = 2000;

/// How long the window waits for the preview of a short list.
fn grace() -> Duration {
    #[cfg(test)]
    return Duration::from_millis(tests_hook::GRACE_MS.load(Ordering::SeqCst));
    #[cfg(not(test))]
    Duration::from_millis(100)
}

/// Starts the job that renames the items of the plan.
pub(crate) type ApplyRename = Rc<dyn Fn(&RenamePlan, RenameDone)>;
/// Starts the job that undoes the last batch; `Err` says why it does not.
pub(crate) type UndoRename = Rc<dyn Fn(RenameDone) -> Result<(), String>>;
pub(crate) type CanUndo = Rc<dyn Fn() -> bool>;

/// The rename log of the operations controller, as the tool sees it.
pub(crate) struct Callbacks {
    pub apply: ApplyRename,
    pub undo: UndoRename,
    pub can_undo: CanUndo,
}

/// The placeholders of the insert menu: group, then (menu text, inserted
/// text); `|` in the inserted text marks where the cursor ends up.
pub(crate) const PLACEHOLDERS: &[(&str, &[(&str, &str)])] = &[
    (
        n_!("Name and extension"),
        &[
            (n_!("Name [N]"), "[N]"),
            (n_!("Name, characters 2 to 5 [N2-5]"), "[N2-5]"),
            (n_!("Name from the 2nd character [N2-]"), "[N2-]"),
            (n_!("Last 3 characters of the name [N-3-]"), "[N-3-]"),
            (n_!("Extension [E]"), "[E]"),
            (n_!("Parent folder name [P]"), "[P]"),
            (n_!("Grandparent folder name [G]"), "[G]"),
        ],
    ),
    (
        n_!("Counter"),
        &[
            (n_!("Counter [C]"), "[C]"),
            (
                n_!("Counter, start 10, step 5, 3 digits [C10+5:3]"),
                "[C10+5:3]",
            ),
            (n_!("Letter counter [Caa]"), "[Caa]"),
        ],
    ),
    (
        n_!("Date and time"),
        &[
            (n_!("Date [d]"), "[d]"),
            (n_!("Time [t]"), "[t]"),
            (n_!("Year, 4 digits [Y]"), "[Y]"),
            (n_!("Year, 2 digits [YY]"), "[YY]"),
            (n_!("Month [M]"), "[M]"),
            (n_!("Day [D]"), "[D]"),
            (n_!("Hour [h]"), "[h]"),
            (n_!("Minute [m]"), "[m]"),
            (n_!("Second [s]"), "[s]"),
        ],
    ),
    (
        n_!("Photo, music and video"),
        &[
            (
                n_!("Date taken [=media.date_taken:Y-M-D]"),
                "[=media.date_taken:Y-M-D]",
            ),
            (
                n_!("Date and time taken [=media.date_taken]"),
                "[=media.date_taken]",
            ),
            (
                n_!("Camera maker [=media.camera_make]"),
                "[=media.camera_make]",
            ),
            (
                n_!("Camera model [=media.camera_model]"),
                "[=media.camera_model]",
            ),
            (n_!("Width [=media.width]"), "[=media.width]"),
            (n_!("Height [=media.height]"), "[=media.height]"),
            (n_!("Artist [=media.artist]"), "[=media.artist]"),
            (n_!("Album [=media.album]"), "[=media.album]"),
            (n_!("Title [=media.title]"), "[=media.title]"),
            (n_!("Track, 2 digits [=media.track:2]"), "[=media.track:2]"),
            (n_!("Disc [=media.disc]"), "[=media.disc]"),
            (n_!("Year [=media.year]"), "[=media.year]"),
            (n_!("Genre [=media.genre]"), "[=media.genre]"),
            (n_!("Duration [=media.duration]"), "[=media.duration]"),
        ],
    ),
    (
        n_!("Case"),
        &[
            (n_!("Upper case from here [U]"), "[U]"),
            (n_!("Lower case from here [L]"), "[L]"),
            (n_!("First letter of each word [F]"), "[F]"),
            (n_!("Original case [n]"), "[n]"),
        ],
    ),
    (
        n_!("Expression and brackets"),
        &[
            (n_!("Rhai expression [=…]"), "[=|]"),
            (n_!("Literal [ as [[]"), "[[]"),
            (n_!("Literal ] as []]"), "[]]"),
        ],
    ),
];

/// One step of the pipeline in the editor.
#[derive(Clone)]
struct StepState {
    spec: RenameSpec,
    /// Steps that are switched off are kept in the list but not run (and not
    /// saved in presets).
    enabled: bool,
}

impl StepState {
    fn new(spec: RenameSpec) -> Self {
        Self {
            spec,
            enabled: true,
        }
    }
}

/// Where a pipeline error shows up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorField {
    Name,
    Extension,
    Search,
    Script,
}

/// A pipeline error, mapped to the editor's step numbers.
#[derive(Clone)]
struct EditorError {
    /// Index of the step in the editor's list.
    step: Option<usize>,
    field: ErrorField,
    /// The message of the field itself.
    message: String,
    /// The message with the step it belongs to.
    full: String,
}

struct StepRow {
    row: gtk::ListBoxRow,
    summary: gtk::Label,
    icon: gtk::Image,
}

/// The preview of one pipeline over the items.
struct Computed {
    plan: RenamePlan,
    error: Option<EditorError>,
    rows: Vec<RowView>,
}

/// What the GUI tests count and slow down in the reading worker.
#[cfg(test)]
pub(crate) mod tests_hook {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use lcmd_core::{CancelToken, Entry};

    /// Files whose details were read.
    pub(crate) static READS: AtomicUsize = AtomicUsize::new(0);
    /// Milliseconds the preview of a short list is waited for: long, so that a busy
    /// computer changes nothing.
    pub(crate) static GRACE_MS: AtomicU64 = AtomicU64::new(10_000);
    /// Milliseconds the worker waits (in steps, until cancelled) before it reads.
    pub(crate) static DELAY_MS: AtomicU64 = AtomicU64::new(0);

    pub(super) fn before_reading(missing: Vec<Entry>, cancel: &CancelToken) -> Vec<Entry> {
        let mut left = DELAY_MS.load(Ordering::SeqCst);
        while left > 0 && !cancel.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(10));
            left = left.saturating_sub(10);
        }
        missing
    }
}

/// Photo, music and video details being read on a worker thread. Dropping it
/// stops the worker.
struct Reading {
    cancel: CancelToken,
    done: Arc<AtomicUsize>,
    total: usize,
    /// The preview waits for it: the status line follows it.
    awaited: Cell<bool>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The tool: widgets from the UI file plus the editing state.
pub(crate) struct Tool {
    parent: glib::WeakRef<LcmdWindow>,
    builder: gtk::Builder,
    content: gtk::Widget,
    /// The toast overlay of a window of its own; a page has one already.
    toasts: RefCell<Option<adw::ToastOverlay>>,
    callbacks: Callbacks,
    registry: Arc<VfsRegistry>,
    /// Shown as a page of the main window (not in a window of its own).
    inline: bool,
    /// The items in the order they were given (the panel's order).
    given: Vec<Entry>,
    /// The items in the order of the rename (the counter follows it).
    entries: RefCell<Arc<Vec<Entry>>>,
    steps: RefCell<Vec<StepState>>,
    selected_step: Cell<usize>,
    /// Set while the editor is filled from the state: its change handlers
    /// must not write back.
    loading: Cell<bool>,
    preview: Preview,
    /// The plan of the preview on screen, only while it belongs to the current
    /// rules, script, order and items: nothing else is ever renamed.
    plan: RefCell<Option<RenamePlan>>,
    error: RefCell<Option<EditorError>>,
    pending: RefCell<Option<glib::SourceId>>,
    /// Counts the changes of the rules, script, order and items, so that a
    /// preview built for an earlier state is dropped.
    revision: Cell<u64>,
    /// A preview is being built on a worker thread.
    computing: Cell<bool>,
    /// The photo, music and video details read while the tool is open.
    media: RefCell<MediaCache>,
    /// The read under way; the preview waits for it.
    reading: RefCell<Option<Reading>>,
    /// The fields of plugins the rules name, asked for once, and what the
    /// preview still waits for.
    fields: RefCell<(Vec<String>, Option<Waiting>)>,
    /// The preset shown in the editor; `None` is the default.
    current_preset: RefCell<Option<String>>,
    /// The chips of the options that are not at their default.
    chips: RefCell<Vec<gtk::Widget>>,
    /// The page was left to view an item: come back to the list.
    viewing: Cell<bool>,
    step_rows: RefCell<Vec<StepRow>>,
    /// A batch was applied and can be undone, or is under way; editing is paused.
    applied: Cell<bool>,
    /// A multi-rename or its undo that this tool started is under way.
    busy: Cell<bool>,
    result: RefCell<(usize, String)>,
    /// Highlighting and completion of the Rhai editors, by widget id (kept for the
    /// GUI tests; the widgets own the editors).
    #[cfg_attr(not(test), allow(dead_code))]
    editors: Vec<(&'static str, crate::dialogs::script_editor::Attached)>,
    /// The `rename.*` actions of the menus and keys.
    actions: gio::SimpleActionGroup,
    /// Itself, for callbacks set up from `&self` methods.
    myself: RefCell<std::rc::Weak<Tool>>,
}

thread_local! {
    /// The tools that are open, oldest first: each main window has its own
    /// (a window or an inline page over that window), so there can be several.
    static OPEN: RefCell<Vec<std::rc::Weak<Tool>>> = const { RefCell::new(Vec::new()) };
}

/// The tool opened last that is still open, if any (for the self-test and GUI tests).
pub(crate) fn current() -> Option<Rc<Tool>> {
    OPEN.with(|open| open.borrow().iter().rev().find_map(std::rc::Weak::upgrade))
}

/// Tells every open tool that the shared log has changed, so that its buttons follow
/// it; `undone`: the last batch was undone, by whatever tool or command.
pub(crate) fn log_changed(undone: bool) {
    let tools: Vec<_> = OPEN.with(|open| {
        open.borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .collect()
    });
    for tool in tools {
        tool.log_changed(undone);
    }
}

fn find<T: IsA<glib::Object>>(builder: &gtk::Builder, id: &str) -> T {
    builder
        .object(id)
        .unwrap_or_else(|| panic!("missing multi-rename UI object {id}"))
}

/// Connects a one-argument signal to a method of the tool without keeping it
/// alive.
macro_rules! hook {
    ($tool:expr, $widget:expr, $signal:ident, |$t:ident| $body:expr) => {{
        let weak = Rc::downgrade($tool);
        $widget.$signal(move |_| {
            if let Some($t) = weak.upgrade() {
                $body;
            }
        });
    }};
}

fn show_error(label: &gtk::Label, message: Option<&str>) {
    label.set_visible(message.is_some());
    label.set_text(message.unwrap_or_default());
}

fn set_error_class(widget: &impl IsA<gtk::Widget>, error: bool) {
    if error {
        widget.add_css_class("error");
    } else {
        widget.remove_css_class("error");
    }
}

fn text_of(buffer: &gtk::TextBuffer) -> String {
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string()
}

fn step_summary(spec: &RenameSpec) -> String {
    let mut text = spec.mask.clone();
    if let Some(extension) = spec.extension_mask.as_deref().filter(|ext| !ext.is_empty()) {
        text.push('.');
        text.push_str(extension);
    }
    if spec.search_replace.is_some() {
        // Translators: summary of a rename step; {mask} is the name mask (and extension mask).
        text = gettext("{mask} · search and replace").fill(&[("mask", &text)]);
    }
    text
}

fn items_word(count: usize) -> String {
    lcmd_core::plural::plural_len(count, "1 item", "{n} items")
}

fn is_error_free(item: &lcmd_core::RenameItem) -> bool {
    item.error.is_none()
}

/// The warning about a `$…` that names no group.
fn missing_group_text(group: &lcmd_core::rename::MissingGroup) -> String {
    match &group.meant {
        // Translators: multi-rename, replacement of a regular expression.
        // {reference} is what was typed (such as $1_old), {name} the group it
        // names (1_old), {write} how to write it (${1}_old), {group} the group
        // that was probably meant (1).
        Some((meant, write)) => gettext(
            "{reference} names a group “{name}”, which the search does not have. Write {write} for group {group}.",
        )
        .fill(&[
            ("reference", &group.reference),
            ("name", &group.name),
            ("write", write),
            ("group", meant),
        ]),
        // Translators: multi-rename, replacement of a regular expression.
        // {reference} is what was typed (such as $2), {name} the group (2).
        None => gettext(
            "The search has no group “{name}”: {reference} is replaced with nothing.",
        )
        .fill(&[("name", &group.name), ("reference", &group.reference)]),
    }
}

/// Builds the plan and the rows of the preview. Runs on a worker thread for
/// large lists, so it uses no widget.
fn compute(
    entries: &[Entry],
    pipeline: &RenamePipeline,
    map: &[usize],
    registry: &VfsRegistry,
    media: &MediaCache,
) -> Computed {
    let info = move |location: &Location| registry.info(location);
    let engine = crate::panel::custom_columns::engine();
    let (plan, error) = match pipeline.compile(engine) {
        Ok(compiled) => (
            RenamePlan::build_compiled_media(entries, &compiled, &info, media),
            None,
        ),
        Err(error) => (
            RenamePlan::build_pipeline_with(entries, pipeline, engine, &info),
            Some(Tool::editor_error(&error, map)),
        ),
    };
    let unchanged_text = gettext("Unchanged");
    let changes_text = gettext("Will be renamed");
    let rows = plan
        .items
        .iter()
        .zip(entries)
        .map(|(item, entry)| {
            let old = entry.name.to_string_lossy();
            let new = if item.from.as_os_str().is_empty() {
                old.clone().into_owned()
            } else {
                item.new_name()
            };
            // Shown only: the plan keeps the real names.
            let new = lcmd_core::shown_name(&new).into_owned();
            let old = lcmd_core::shown_name(&old).into_owned();
            let (state, status) = match &item.error {
                Some(error) => (RowState::Problem, error.clone()),
                None if item.skipped.is_some() => {
                    (RowState::Skipped, item.skipped.clone().unwrap_or_default())
                }
                None if item.from == item.to => (RowState::Unchanged, unchanged_text.clone()),
                None => (RowState::Changes, changes_text.clone()),
            };
            RowView {
                status,
                state,
                directory: matches!(entry.kind, EntryKind::Dir),
                old,
                new,
            }
        })
        .collect();
    Computed { plan, error, rows }
}

/// "1, 2, 3" as the counter writes it, for the button that opens its settings.
fn counter_sample(counter: &RenameCounter) -> String {
    let width = counter.digits;
    format!(
        "{:0width$}, {:0width$}…",
        counter.value(0),
        counter.value(1)
    )
}

/// The status line: the number of items and what happens to them.
fn summary(
    total: usize,
    changes: usize,
    unchanged: usize,
    skipped: usize,
    problems: usize,
) -> String {
    let mut parts = vec![items_word(total)];
    if changes > 0 {
        parts.push(ngettext(
            "1 will be renamed",
            "{n} will be renamed",
            changes as u64,
        ));
    }
    if problems == 0 && changes == 0 {
        parts.push(gettext("nothing to rename"));
    } else if unchanged > 0 {
        parts.push(ngettext("1 unchanged", "{n} unchanged", unchanged as u64));
    }
    if skipped > 0 {
        parts.push(ngettext(
            "1 keeps its name for lack of a value",
            "{n} keep their names for lack of a value",
            skipped as u64,
        ));
    }
    if problems > 0 {
        parts.push(lcmd_core::plural::plural_len(
            problems,
            "1 problem",
            "{n} problems",
        ));
    }
    parts.join(" · ")
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl Tool {
    fn w<T: IsA<glib::Object>>(&self, id: &str) -> T {
        find(&self.builder, id)
    }

    /// A widget of the tool by its id in the UI file.
    pub(crate) fn widget<T: IsA<glib::Object>>(&self, id: &str) -> T {
        self.w(id)
    }

    /// The highlighting and completion of the editor `id` (`script_text`,
    /// `name_mask`, `ext_mask`).
    #[cfg(test)]
    pub(crate) fn editor(&self, id: &str) -> crate::dialogs::script_editor::Attached {
        self.editors
            .iter()
            .find(|(name, _)| *name == id)
            .map(|(_, attached)| attached.clone())
            .expect("an attached editor")
    }

    #[cfg(test)]
    pub(crate) fn action_enabled(&self, name: &str) -> bool {
        self.action(name).is_some_and(|action| action.is_enabled())
    }

    #[cfg(test)]
    pub(crate) fn content(&self) -> gtk::Widget {
        self.content.clone()
    }

    fn window(&self) -> Option<LcmdWindow> {
        self.parent.upgrade()
    }

    fn toast(&self, message: &str) {
        if let Some(window) = self.window() {
            window.notify(crate::window::notice::Notice::new(message));
        }
    }

    // ----- state <-> editor -----

    #[allow(clippy::cast_possible_truncation)]
    fn read_editor(&self) -> RenameSpec {
        let text = |id: &str| self.w::<gtk::Entry>(id).text().to_string();
        let flag = |id: &str| self.w::<adw::SwitchRow>(id).is_active();
        let toggled = |id: &str| self.w::<gtk::ToggleButton>(id).is_active();
        let number = |id: &str| self.w::<adw::SpinRow>(id).value().round() as i64;
        let extension = text("ext_mask");
        let search = text("search");
        let substitute = flag("substitute");
        RenameSpec {
            mask: text("name_mask"),
            extension_mask: (!extension.is_empty()).then_some(extension),
            counter: RenameCounter {
                start: number("counter_start"),
                step: number("counter_step"),
                digits: usize::try_from(number("counter_digits"))
                    .unwrap_or(3)
                    .clamp(1, 20),
            },
            search_replace: (!search.is_empty() || substitute).then(|| SearchReplace {
                search,
                replace: text("replace"),
                regex: toggled("regex"),
                case_sensitive: toggled("case_sensitive"),
            }),
            case: match self.w::<adw::ComboRow>("case_mode").selected() {
                1 => RenameCase::Lower,
                2 => RenameCase::Upper,
                3 => RenameCase::Title,
                _ => RenameCase::Keep,
            },
            extension_mode: if flag("ext_replace") {
                ExtensionMode::Rename
            } else {
                ExtensionMode::Preserve
            },
            search_extension: flag("search_extension"),
            substitute,
            first_only: flag("first_only"),
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn write_editor(&self, spec: &RenameSpec) {
        self.loading.set(true);
        let set_text = |id: &str, text: &str| {
            let row = self.w::<gtk::Entry>(id);
            row.set_text(text);
            row.set_position(-1);
        };
        let set_flag = |id: &str, value: bool| self.w::<adw::SwitchRow>(id).set_active(value);
        set_text("name_mask", &spec.mask);
        set_text(
            "ext_mask",
            spec.extension_mask.as_deref().unwrap_or_default(),
        );
        let rule = spec.search_replace.as_ref();
        set_text("search", rule.map_or("", |rule| rule.search.as_str()));
        set_text("replace", rule.map_or("", |rule| rule.replace.as_str()));
        self.w::<gtk::ToggleButton>("regex")
            .set_active(rule.is_some_and(|rule| rule.regex));
        self.w::<gtk::ToggleButton>("case_sensitive")
            .set_active(rule.is_some_and(|rule| rule.case_sensitive));
        set_flag("substitute", spec.substitute);
        set_flag("first_only", spec.first_only);
        set_flag("search_extension", spec.search_extension);
        set_flag("ext_replace", spec.extension_mode == ExtensionMode::Rename);
        self.w::<adw::ComboRow>("case_mode")
            .set_selected(match spec.case {
                RenameCase::Keep => 0,
                RenameCase::Lower => 1,
                RenameCase::Upper => 2,
                RenameCase::Title => 3,
            });
        self.w::<adw::SpinRow>("counter_start")
            .set_value(spec.counter.start as f64);
        self.w::<adw::SpinRow>("counter_step")
            .set_value(spec.counter.step as f64);
        self.w::<adw::SpinRow>("counter_digits")
            .set_value(spec.counter.digits as f64);
        self.loading.set(false);
        self.refresh_option_marks();
    }

    /// Updates the counter button and the chips of the options that are set.
    fn refresh_option_marks(&self) {
        let spec = self.read_editor();
        self.w::<gtk::MenuButton>("counter_button").set_label(
            // Translators: a button; {sample} shows the first numbers of the
            // counter of the multi-rename tool, such as "001, 002…".
            &gettext("Counter: {sample}").fill(&[("sample", &counter_sample(&spec.counter))]),
        );
        let area: adw::WrapBox = self.w("tools");
        for chip in self.chips.borrow_mut().drain(..) {
            area.remove(&chip);
        }
        let switch = |id: &str| self.w::<adw::SwitchRow>(id).is_active();
        let case = self.w::<adw::ComboRow>("case_mode");
        let mut changed: Vec<(&'static str, String)> = Vec::new();
        if switch("first_only") {
            changed.push(("first_only", gettext("Only first")));
        }
        if switch("substitute") {
            changed.push(("substitute", gettext("Replace the whole name")));
        }
        if switch("search_extension") {
            changed.push(("search_extension", gettext("Include the extension")));
        }
        if case.selected() != 0
            && let Some(item) = case.selected_item().and_downcast::<gtk::StringObject>()
        {
            changed.push(("case_mode", item.string().to_string()));
        }
        if switch("ext_replace") {
            changed.push(("ext_replace", gettext("Drop the original extension")));
        }
        for (id, text) in changed {
            let chip = self.chip(id, &text);
            area.append(&chip);
            self.chips.borrow_mut().push(chip);
        }
    }

    fn chip(&self, id: &'static str, text: &str) -> gtk::Widget {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        content.add_css_class("search-chip");
        let label = gtk::Label::new(Some(text));
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(30);
        content.append(&label);
        let remove = gtk::Button::from_icon_name("window-close-symbolic");
        remove.add_css_class("flat");
        remove.add_css_class("circular");
        remove.set_tooltip_text(Some(&gettext("Reset this option")));
        remove.update_property(&[gtk::accessible::Property::Label(
            // Translators: the name of a button; {option} is what it resets,
            // for example "Only first".
            &gettext("Reset option {option}").fill(&[("option", &text)]),
        )]);
        let builder = self.builder.downgrade();
        remove.connect_clicked(move |_| {
            let Some(builder) = builder.upgrade() else {
                return;
            };
            // The chip (and the button) goes: the focus moves on first.
            find::<gtk::Widget>(&builder, "options_button").grab_focus();
            if id == "case_mode" {
                find::<adw::ComboRow>(&builder, id).set_selected(0);
            } else {
                find::<adw::SwitchRow>(&builder, id).set_active(false);
            }
        });
        content.append(&remove);
        content.upcast()
    }

    /// An edit in the step editor: store it in the step and refresh.
    fn editor_changed(self: &Rc<Self>) {
        if self.loading.get() {
            return;
        }
        let index = self.selected_step.get();
        let spec = self.read_editor();
        {
            let mut steps = self.steps.borrow_mut();
            let Some(step) = steps.get_mut(index) else {
                return;
            };
            step.spec = spec.clone();
        }
        if let Some(step_row) = self.step_rows.borrow().get(index) {
            step_row.summary.set_text(&step_summary(&spec));
        }
        self.refresh_option_marks();
        self.schedule();
    }

    // ----- the step list -----

    fn rebuild_steps_list(self: &Rc<Self>) {
        let list = self.w::<gtk::ListBox>("steps_list");
        crate::a11y::label(&list, &gettext("Steps"));
        crate::a11y::label(
            &self.w::<gtk::DropDown>("saved_scripts"),
            &gettext("Saved script"),
        );
        self.loading.set(true);
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        let mut rows = Vec::new();
        let steps = self.steps.borrow().clone();
        for (index, step) in steps.iter().enumerate() {
            // Translators: title of a step of a multi-rename; {number} is its position, 1 or more.
            let title = gettext("Step {number}").fill(&[("number", &(index + 1))]);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            content.set_margin_start(8);
            content.set_margin_end(8);
            content.set_margin_top(4);
            content.set_margin_bottom(4);
            let check = gtk::CheckButton::new();
            check.set_active(step.enabled);
            check.set_valign(gtk::Align::Center);
            check.set_tooltip_text(Some(&gettext("Run this step")));
            crate::a11y::label(
                &check,
                // Translators: {step} is for example "Step 2".
                &gettext("Run {step}").fill(&[("step", &title)]),
            );
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |check| {
                if let Some(tool) = weak.upgrade() {
                    tool.step_toggled(index, check.is_active());
                }
            });
            content.append(&check);
            content.append(&gtk::Label::new(Some(&title)));
            let summary = gtk::Label::new(Some(&step_summary(&step.spec)));
            summary.add_css_class("dim-label");
            summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
            summary.set_hexpand(true);
            summary.set_xalign(0.0);
            content.append(&summary);
            let icon = gtk::Image::from_icon_name("dialog-error-symbolic");
            icon.add_css_class("error");
            icon.set_visible(false);
            content.append(&icon);
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&content));
            list.append(&row);
            rows.push(StepRow { row, summary, icon });
        }
        let selected = self.selected_step.get().min(steps.len().saturating_sub(1));
        self.selected_step.set(selected);
        if let Some(row) = rows.get(selected) {
            list.select_row(Some(&row.row));
        }
        *self.step_rows.borrow_mut() = rows;
        self.loading.set(false);
        let strip = self.w::<gtk::Box>("steps_strip");
        let focused = self.focus().is_some_and(|focus| focus.is_ancestor(&strip));
        strip.set_visible(steps.len() > 1);
        if focused && steps.len() <= 1 {
            self.w::<gtk::Entry>("name_mask").grab_focus();
        }
        self.show_editor_errors();
        self.update_step_buttons();
    }

    fn step_toggled(self: &Rc<Self>, index: usize, enabled: bool) {
        if self.loading.get() {
            return;
        }
        if let Some(step) = self.steps.borrow_mut().get_mut(index) {
            step.enabled = enabled;
        }
        self.schedule();
    }

    fn update_step_buttons(&self) {
        let count = self.steps.borrow().len();
        let selected = self.selected_step.get();
        self.w::<gtk::Button>("remove_step")
            .set_sensitive(count > 1);
        self.w::<gtk::Label>("step_heading").set_visible(count > 1);
        self.w::<gtk::Button>("step_up").set_sensitive(selected > 0);
        self.w::<gtk::Button>("step_down")
            .set_sensitive(selected + 1 < count);
        self.w::<gtk::Label>("step_heading")
            // Translators: heading of the step being edited; {number} is its position.
            .set_text(&gettext("Step {number}").fill(&[("number", &(selected + 1))]));
    }

    fn select_step(self: &Rc<Self>, index: usize) {
        let spec = {
            let steps = self.steps.borrow();
            let Some(step) = steps.get(index) else { return };
            step.spec.clone()
        };
        self.selected_step.set(index);
        self.write_editor(&spec);
        self.update_step_buttons();
        self.show_editor_errors();
    }

    fn add_step(self: &Rc<Self>) {
        let at = (self.selected_step.get() + 1).min(self.steps.borrow().len());
        self.steps
            .borrow_mut()
            .insert(at, StepState::new(RenameSpec::default()));
        self.selected_step.set(at);
        self.rebuild_steps_list();
        self.select_step(at);
        self.schedule();
    }

    fn duplicate_step(self: &Rc<Self>) {
        let index = self.selected_step.get();
        let Some(step) = self.steps.borrow().get(index).cloned() else {
            return;
        };
        self.steps.borrow_mut().insert(index + 1, step);
        self.selected_step.set(index + 1);
        self.rebuild_steps_list();
        self.select_step(index + 1);
        self.schedule();
    }

    fn remove_step(self: &Rc<Self>) {
        let index = self.selected_step.get();
        let selected = {
            let mut steps = self.steps.borrow_mut();
            if steps.len() <= 1 {
                return;
            }
            steps.remove(index);
            index.min(steps.len() - 1)
        };
        self.selected_step.set(selected);
        self.rebuild_steps_list();
        self.select_step(selected);
        self.schedule();
    }

    fn move_step(self: &Rc<Self>, up: bool) {
        let index = self.selected_step.get();
        let moved = {
            let mut steps = self.steps.borrow_mut();
            if up {
                order::move_up(&mut steps, index)
            } else {
                order::move_down(&mut steps, index)
            }
        };
        if let Some(index) = moved {
            self.selected_step.set(index);
            self.rebuild_steps_list();
            self.select_step(index);
            self.schedule();
        }
    }

    /// Replaces the steps (a loaded preset) and shows the first one.
    fn set_steps(self: &Rc<Self>, specs: Vec<RenameSpec>) {
        let steps = if specs.is_empty() {
            vec![StepState::new(RenameSpec::default())]
        } else {
            specs.into_iter().map(StepState::new).collect()
        };
        *self.steps.borrow_mut() = steps;
        self.selected_step.set(0);
        self.rebuild_steps_list();
        self.select_step(0);
    }

    /// The pipeline to run: the enabled steps and the script. The second
    /// value maps their positions to the editor's step numbers.
    fn pipeline(&self) -> (RenamePipeline, Vec<usize>) {
        let steps = self.steps.borrow();
        let mut specs = Vec::new();
        let mut map = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            if step.enabled {
                specs.push(step.spec.clone());
                map.push(index);
            }
        }
        let script = self.script_text();
        (
            RenamePipeline {
                steps: specs,
                script: (!script.trim().is_empty()).then_some(script),
            },
            map,
        )
    }

    /// The pipeline as the editor describes it.
    #[cfg(test)]
    pub(crate) fn current_pipeline(&self) -> RenamePipeline {
        self.pipeline().0
    }

    pub(crate) fn script_text(&self) -> String {
        text_of(&self.w::<gtk::TextView>("script_text").buffer())
    }

    fn set_script_text(&self, text: &str) {
        self.loading.set(true);
        self.w::<gtk::TextView>("script_text")
            .buffer()
            .set_text(text);
        self.loading.set(false);
    }

    // ----- errors -----

    fn editor_error(error: &PipelineError, map: &[usize]) -> EditorError {
        let ui_step = |step: usize| map.get(step.saturating_sub(1)).copied();
        match error {
            PipelineError::Mask { step, part, source } => {
                let ui = ui_step(*step);
                // Translators: used in "Step 2, name mask: <error>"; a part of a rename step.
                let what = match part {
                    MaskPart::Name => gettext("name mask"),
                    MaskPart::Extension => gettext("extension mask"),
                };
                EditorError {
                    step: ui,
                    field: match part {
                        MaskPart::Name => ErrorField::Name,
                        MaskPart::Extension => ErrorField::Extension,
                    },
                    message: source.to_string(),
                    // Translators: {number} is the step, {what} the part of it ("name mask"
                    // or "extension mask") and {error} the problem found there.
                    full: gettext("Step {number}, {what}: {error}").fill(&[
                        ("number", &ui.map_or(*step, |i| i + 1)),
                        ("what", &what),
                        ("error", source),
                    ]),
                }
            }
            PipelineError::Search { step, source } => {
                let ui = ui_step(*step);
                EditorError {
                    step: ui,
                    field: ErrorField::Search,
                    message: source.to_string(),
                    // Translators: {number} is the step, {error} the problem found there.
                    full: gettext("Step {number}, search and replace: {error}")
                        .fill(&[("number", &ui.map_or(*step, |i| i + 1)), ("error", source)]),
                }
            }
            PipelineError::Script(source) => EditorError {
                step: None,
                field: ErrorField::Script,
                message: source.to_string(),
                // Translators: {error} is the problem found in the Rhai script.
                full: gettext("Script: {error}").fill(&[("error", source)]),
            },
        }
    }

    /// Puts the current error under its field, on the step row and on the
    /// Script page.
    fn show_editor_errors(&self) {
        let error = self.error.borrow().clone();
        let selected = self.selected_step.get();
        let here = |field: ErrorField| {
            error
                .as_ref()
                .filter(|error| error.field == field && error.step.is_none_or(|s| s == selected))
                .map(|error| error.message.clone())
        };
        let name = here(ErrorField::Name);
        let extension = here(ErrorField::Extension);
        let search = here(ErrorField::Search);
        let script = here(ErrorField::Script);
        let mask_message = match (&name, &extension) {
            (Some(name), Some(extension)) => Some(format!("{name}\n{extension}")),
            (Some(message), None) => Some(
                // Translators: {error} is the problem found in the name mask.
                gettext("Name mask: {error}").fill(&[("error", message)]),
            ),
            (None, Some(message)) => Some(
                // Translators: {error} is the problem found in the extension mask.
                gettext("Extension mask: {error}").fill(&[("error", message)]),
            ),
            (None, None) => None,
        };
        show_error(&self.w("mask_error"), mask_message.as_deref());
        show_error(&self.w("search_error"), search.as_deref());
        show_error(&self.w("script_error"), script.as_deref());
        self.show_group_warning();
        set_error_class(&self.w::<gtk::Entry>("name_mask"), name.is_some());
        set_error_class(&self.w::<gtk::Entry>("ext_mask"), extension.is_some());
        set_error_class(&self.w::<gtk::Entry>("search"), search.is_some());
        self.w::<adw::ViewStackPage>("script_page")
            .set_needs_attention(
                error
                    .as_ref()
                    .is_some_and(|error| error.field == ErrorField::Script),
            );
        for (index, row) in self.step_rows.borrow().iter().enumerate() {
            row.icon.set_visible(
                error
                    .as_ref()
                    .is_some_and(|error| error.step == Some(index)),
            );
        }
        let top = self.w::<gtk::Label>("pipeline_error");
        let line = error
            .as_ref()
            .map(|error| error.full.split_whitespace().collect::<Vec<_>>().join(" "));
        show_error(&top, line.as_deref());
        top.set_tooltip_text(error.as_ref().map(|error| error.full.as_str()));
    }

    /// Says below the fields that the replacement of a step names a group its
    /// search does not have: the step shown first, then any other that is on.
    /// The text stays as typed.
    fn show_group_warning(&self) {
        let selected = self.selected_step.get();
        let (pipeline, map) = self.pipeline();
        let step_of = |index: usize| map.get(index).copied().unwrap_or(index);
        let mut steps: Vec<_> = pipeline
            .steps
            .iter()
            .enumerate()
            .map(|(index, spec)| (step_of(index), spec))
            .collect();
        steps.sort_by_key(|(step, _)| (*step != selected, *step));
        let warning = steps.into_iter().find_map(|(step, spec)| {
            let group = spec
                .search_replace
                .as_ref()?
                .missing_groups()
                .into_iter()
                .next()?;
            let text = missing_group_text(&group);
            Some(if step == selected {
                (true, text)
            } else {
                // Translators: {number} is the step of a multi-rename, {error}
                // the problem found there.
                let text = gettext("Step {number}, search and replace: {error}")
                    .fill(&[("number", &(step + 1)), ("error", &text)]);
                (false, text)
            })
        });
        let label: gtk::Label = self.w("search_warning");
        show_error(&label, warning.as_ref().map(|(_, text)| text.as_str()));
        let replace: gtk::Entry = self.w("replace");
        if warning.is_some_and(|(here, _)| here) {
            replace.add_css_class("warning");
        } else {
            replace.remove_css_class("warning");
        }
    }

    // ----- the preview -----

    /// Rebuilds the preview after a short pause (edits come in bursts).
    fn schedule(self: &Rc<Self>) {
        if self.loading.get() || self.applied.get() {
            return;
        }
        self.invalidate();
        if let Some(id) = self.pending.borrow_mut().take() {
            id.remove();
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(PREVIEW_DELAY, move || {
            if let Some(tool) = weak.upgrade() {
                // The source is gone once it has run: do not remove it.
                tool.pending.borrow_mut().take();
                tool.rebuild();
            }
        });
        *self.pending.borrow_mut() = Some(id);
    }

    /// Something the preview is built from has changed: its plan must not be
    /// applied any more. A large list takes a while to preview again, so
    /// Rename is off until then.
    fn invalidate(&self) {
        self.revision.set(self.revision.get() + 1);
        self.plan.borrow_mut().take();
        if self.entries.borrow().len() > ASYNC_ABOVE {
            self.show_updating();
        }
    }

    /// Runs a scheduled rebuild now (before Apply, and in tests).
    pub(crate) fn flush(self: &Rc<Self>) {
        let pending = self.pending.borrow_mut().take();
        if let Some(id) = pending {
            id.remove();
            self.rebuild();
        }
    }

    fn rebuild_now(self: &Rc<Self>) {
        self.invalidate();
        if let Some(id) = self.pending.borrow_mut().take() {
            id.remove();
        }
        self.rebuild();
    }

    fn rebuild(self: &Rc<Self>) {
        if self.applied.get() || self.wait_for_media() || self.wait_for_fields() {
            return;
        }
        // The build under way starts the next one when it ends.
        if self.computing.replace(true) {
            self.show_updating();
            return;
        }
        let revision = self.revision.get();
        let (pipeline, map) = self.pipeline();
        let entries = Arc::clone(&self.entries.borrow());
        let short = entries.len() <= ASYNC_ABOVE;
        let registry = Arc::clone(&self.registry);
        let media = self.media.borrow().clone();
        let (built, preview) = std::sync::mpsc::channel();
        let worker = gio::spawn_blocking(move || {
            let _ = built.send(compute(
                &entries,
                &pipeline,
                &map,
                registry.as_ref(),
                &media,
            ));
        });
        if short {
            use std::sync::mpsc::RecvTimeoutError;
            match preview.recv_timeout(grace()) {
                Ok(computed) => return self.finish_build(revision, Some(computed)),
                Err(RecvTimeoutError::Disconnected) => return self.finish_build(revision, None),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        self.show_updating();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let _ = worker.await;
            if let Some(tool) = weak.upgrade() {
                tool.finish_build(revision, preview.try_recv().ok());
            }
        });
    }

    /// The preview on screen is not that of the rules any more.
    fn show_updating(&self) {
        self.set_status(&gettext("Updating the preview…"));
        self.w::<gtk::Button>("rename").set_sensitive(false);
    }

    /// A worker has built the preview of `revision`, or failed (`None`).
    fn finish_build(self: &Rc<Self>, revision: u64, computed: Option<Computed>) {
        self.computing.set(false);
        // The rows now say what was renamed.
        if self.applied.get() {
            return;
        }
        if revision != self.revision.get() {
            // A scheduled rebuild will come by itself.
            if self.pending.borrow().is_none() {
                self.rebuild();
            }
        } else if let Some(computed) = computed {
            self.show_computed(computed);
        } else {
            self.set_status(&gettext("The preview could not be built"));
        }
    }

    /// What a worker that failed leaves behind.
    #[cfg(test)]
    pub(crate) fn fail_build(self: &Rc<Self>) {
        if let Some(id) = self.pending.borrow_mut().take() {
            id.remove();
        }
        self.finish_build(self.revision.get(), None);
    }

    // ----- photo, music and video details -----

    #[cfg(test)]
    pub(crate) fn is_reading(&self) -> bool {
        self.reading.borrow().is_some()
    }

    #[cfg(test)]
    pub(crate) fn reading_token(&self) -> Option<CancelToken> {
        self.reading
            .borrow()
            .as_ref()
            .map(|reading| reading.cancel.clone())
    }

    /// Whether the rules need details that are not read yet. Then the read is
    /// started (or goes on), there is no plan and Rename waits; when no rule
    /// needs them any more, a read under way is stopped. It goes on while the
    /// rules have a mistake (a mask being typed), so that no file is read twice.
    fn wait_for_media(self: &Rc<Self>) -> bool {
        let (pipeline, _) = self.pipeline();
        let Ok(compiled) = pipeline.compile(crate::panel::custom_columns::engine()) else {
            // The preview shows the mistake.
            if let Some(reading) = self.reading.borrow().as_ref() {
                reading.awaited.set(false);
            }
            return false;
        };
        let missing = if compiled.uses_media() {
            self.media.borrow().missing(&self.given)
        } else {
            Vec::new()
        };
        if missing.is_empty() {
            self.reading.borrow_mut().take();
            return false;
        }
        self.plan.borrow_mut().take();
        *self.error.borrow_mut() = None;
        self.show_editor_errors();
        self.w::<gtk::Button>("rename").set_sensitive(false);
        if self.reading.borrow().is_none() {
            self.start_reading(missing);
        }
        if let Some(reading) = self.reading.borrow().as_ref() {
            reading.awaited.set(true);
        }
        self.show_reading_progress();
        true
    }

    /// Whether the rules name fields of plugins that are not read yet. Then
    /// they are asked for, there is no plan and Rename waits.
    fn wait_for_fields(self: &Rc<Self>) -> bool {
        let (pipeline, _) = self.pipeline();
        let mut keys: Vec<String> = pipeline
            .steps
            .iter()
            .flat_map(|step| [Some(&step.mask), step.extension_mask.as_ref()])
            .flatten()
            .chain(pipeline.script.as_ref())
            .flat_map(|text| lcmd_core::plugin_fields::keys_in(text))
            .collect();
        keys.sort();
        keys.dedup();
        if self.fields.borrow().0 != keys {
            let requests: Vec<_> = self
                .given
                .iter()
                .filter_map(|entry| fields::request(&Arc::new(entry.clone()), &keys, true))
                .collect();
            let waiting = (!requests.is_empty()).then(|| {
                let weak = Rc::downgrade(self);
                fields::when_done(requests, move |error| {
                    let Some(tool) = weak.upgrade() else { return };
                    tool.fields.borrow_mut().1 = None;
                    if tool.pending.borrow().is_none() {
                        tool.rebuild();
                    }
                    if let Some(error) = error {
                        tool.set_status(&error);
                    }
                })
            });
            // The old request goes after the new one holds what they share.
            let old = self.fields.replace((keys, waiting));
            drop(old);
        }
        if self.fields.borrow().1.is_none() {
            return false;
        }
        self.plan.borrow_mut().take();
        *self.error.borrow_mut() = None;
        self.show_editor_errors();
        self.w::<gtk::Button>("rename").set_sensitive(false);
        self.set_status(&gettext("Reading file details…"));
        true
    }

    fn start_reading(self: &Rc<Self>, missing: Vec<Entry>) {
        let cancel = CancelToken::default();
        let done = Arc::new(AtomicUsize::new(0));
        *self.reading.borrow_mut() = Some(Reading {
            cancel: cancel.clone(),
            done: Arc::clone(&done),
            total: missing.len(),
            awaited: Cell::new(true),
        });
        // The status follows the worker while this read is the current one.
        let weak = Rc::downgrade(self);
        let ticking = cancel.clone();
        glib::timeout_add_local(READING_TICK, move || match weak.upgrade() {
            Some(tool) if !ticking.is_cancelled() && tool.reading.borrow().is_some() => {
                tool.show_reading_progress();
                glib::ControlFlow::Continue
            }
            _ => glib::ControlFlow::Break,
        });
        let token = cancel.clone();
        let worker = gio::spawn_blocking(move || {
            #[cfg(test)]
            let missing = tests_hook::before_reading(missing, &token);
            read_media_batch(&missing, &token, &done)
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let read = worker.await;
            let Some(tool) = weak.upgrade() else { return };
            let failed = read.is_err();
            if let Ok(read) = read {
                #[cfg(test)]
                tests_hook::READS.fetch_add(read.len(), Ordering::SeqCst);
                tool.media.borrow_mut().extend(read);
            }
            // A stopped read: another one may be under way.
            if cancel.is_cancelled() {
                return;
            }
            tool.reading.borrow_mut().take();
            if failed {
                tool.set_status(&gettext("The preview could not be built"));
            } else if tool.pending.borrow().is_none() {
                // A scheduled rebuild comes by itself.
                tool.rebuild();
            }
        });
    }

    fn show_reading_progress(&self) {
        let Some((done, total)) = self
            .reading
            .borrow()
            .as_ref()
            .filter(|reading| reading.awaited.get())
            .map(|reading| (reading.done.load(Ordering::Relaxed), reading.total))
        else {
            return;
        };
        // Translators: progress in the multi-rename tool while it reads photo,
        // music and video details; {done} and {total} are numbers of files.
        self.set_status(
            &gettext("Reading file details: {done} of {total}…")
                .fill(&[("done", &done), ("total", &total)]),
        );
    }

    fn show_computed(&self, computed: Computed) {
        let Computed { plan, error, rows } = computed;
        *self.error.borrow_mut() = error;
        self.show_editor_errors();
        self.preview.set_rows(rows);
        let problems = plan
            .items
            .iter()
            .filter(|item| !is_error_free(item))
            .count();
        let changes = plan
            .items
            .iter()
            .filter(|item| is_error_free(item) && item.from != item.to)
            .count();
        let skipped = plan
            .items
            .iter()
            .filter(|item| item.skipped.is_some())
            .count();
        let unchanged = plan.items.len() - problems - changes - skipped;
        self.set_status(&summary(
            plan.items.len(),
            changes,
            unchanged,
            skipped,
            problems,
        ));
        self.w::<gtk::Button>("rename")
            .set_sensitive(plan.is_valid() && changes > 0);
        *self.plan.borrow_mut() = Some(plan);
        self.show_list_page();
    }

    fn set_status(&self, text: &str) {
        let label = self.w::<gtk::Label>("status");
        label.set_text(text);
        label.set_tooltip_text(Some(text));
    }

    /// Shows the list, or why nothing is listed.
    fn show_list_page(&self) {
        let empty = self.preview.is_empty();
        let page: adw::StatusPage = self.w("empty");
        page.set_title(&match self.preview.show_mode() {
            Show::Problems => gettext("No problems"),
            _ => gettext("Nothing will be renamed"),
        });
        let stack = self.w::<gtk::Stack>("list_stack");
        let focused = self.list_has_focus();
        stack.set_visible_child_name(if empty { "empty" } else { "list" });
        if empty && focused {
            self.w::<gtk::DropDown>("filter").grab_focus();
        }
    }

    /// The preview rows as texts: old name, new name, status.
    pub(crate) fn preview(&self) -> Vec<(String, String, String)> {
        self.preview
            .rows
            .borrow()
            .iter()
            .map(|row| (row.old.clone(), row.new.clone(), row.status.clone()))
            .collect()
    }

    /// The number of cells of the list (tests: none may pile up).
    #[cfg(test)]
    pub(crate) fn cell_count(&self) -> usize {
        self.preview.cell_count()
    }

    /// The number of listed rows.
    #[cfg(test)]
    pub(crate) fn shown_count(&self) -> u32 {
        self.preview.selection.n_items()
    }

    #[cfg(test)]
    pub(crate) fn can_rename(&self) -> bool {
        self.w::<gtk::Button>("rename").is_sensitive()
    }

    // ----- order of the items -----

    fn resort(self: &Rc<Self>) {
        if self.applied.get() {
            return;
        }
        let descending = self.w::<gtk::ToggleButton>("sort_descending").is_active();
        let mut entries = self.given.clone();
        let key = match self.w::<gtk::DropDown>("sort_key").selected() {
            1 => Some(OrderKey::Name),
            2 => Some(OrderKey::Extension),
            3 => Some(OrderKey::Modified),
            4 => Some(OrderKey::Size),
            _ => None,
        };
        match key {
            Some(key) => order::sort_entries(&mut entries, key, descending),
            None if descending => entries.reverse(),
            None => {}
        }
        *self.entries.borrow_mut() = Arc::new(entries);
        self.show_header_order();
        self.rebuild_now();
    }

    /// The arrow in the header of "Old name" follows the order.
    fn show_header_order(&self) {
        let by_name = self.w::<gtk::DropDown>("sort_key").selected() == 1;
        let order = if self.w::<gtk::ToggleButton>("sort_descending").is_active() {
            gtk::SortType::Descending
        } else {
            gtk::SortType::Ascending
        };
        let loading = self.loading.replace(true);
        self.preview
            .view
            .sort_by_column(by_name.then_some(&self.preview.old_column), order);
        self.loading.set(loading);
    }

    /// A click on the header of "Old name".
    fn header_clicked(self: &Rc<Self>, sorter: &gtk::ColumnViewSorter) {
        if self.loading.get() || self.applied.get() || sorter.primary_sort_column().is_none() {
            return;
        }
        let descending = sorter.primary_sort_order() == gtk::SortType::Descending;
        self.loading.set(true);
        self.w::<gtk::DropDown>("sort_key").set_selected(1);
        self.w::<gtk::ToggleButton>("sort_descending")
            .set_active(descending);
        self.loading.set(false);
        self.resort();
    }

    /// Moves the selected item one place; the counter follows the order.
    pub(crate) fn move_item(self: &Rc<Self>, up: bool) {
        // With a filter the neighbours are not on screen.
        if self.applied.get() || self.preview.show_mode() != Show::All {
            return;
        }
        let Some(selected) = self.preview.selected_item() else {
            return;
        };
        let moved = {
            let mut entries = self.entries.borrow_mut();
            let entries = Arc::make_mut(&mut entries);
            if up {
                order::move_up(entries, selected)
            } else {
                order::move_down(entries, selected)
            }
        };
        if let Some(index) = moved {
            let focused = self.list_has_focus();
            self.rebuild_now();
            self.preview.select_item(index);
            if focused {
                self.preview.focus();
            }
        }
    }

    /// Selects the item at `index` of the preview.
    #[cfg(test)]
    pub(crate) fn select_item(&self, index: u32) {
        self.preview.select_item(index as usize);
    }

    /// The name of the selected item.
    #[cfg(test)]
    pub(crate) fn selected_name_of_item(&self) -> Option<String> {
        let index = self.preview.selected_item()?;
        self.preview
            .rows
            .borrow()
            .get(index)
            .map(|row| row.old.clone())
    }

    // ----- apply and undo -----

    /// Pauses the tool while a job it started is under way.
    fn set_busy(&self, status: &str) {
        self.busy.set(true);
        for id in ["undo", "results"] {
            self.w::<gtk::Button>(id).set_sensitive(false);
        }
        // The fields are paused: the focus goes to the list.
        self.preview.focus();
        self.set_applied(true);
        self.set_status(status);
    }

    /// Whether it renames or undoes now (for the self-test and GUI tests).
    pub(crate) fn is_busy(&self) -> bool {
        self.busy.get()
    }

    /// Back to editing, with a preview of what is there now.
    fn edit_again(self: &Rc<Self>) {
        self.set_applied(false);
        self.w::<gtk::Entry>("name_mask").grab_focus();
        self.w::<gtk::Button>("results").set_sensitive(false);
        self.rebuild_now();
    }

    fn set_applied(&self, applied: bool) {
        self.applied.set(applied);
        for id in ["tools", "stack", "sort_key", "sort_descending"] {
            self.w::<gtk::Widget>(id).set_sensitive(!applied);
        }
        self.update_move_buttons();
        self.update_preset_buttons();
        self.w::<adw::Banner>("banner")
            .set_revealed(applied && !self.busy.get());
        if applied {
            self.w::<gtk::Button>("rename").set_sensitive(false);
        }
    }

    fn update_move_buttons(&self) {
        let movable = !self.applied.get() && self.preview.show_mode() == Show::All;
        for id in ["item_up", "item_down"] {
            self.w::<gtk::Widget>(id).set_sensitive(movable);
        }
    }

    /// Renames the items of the current preview.
    pub(crate) fn apply(self: &Rc<Self>) {
        self.flush();
        if self.applied.get() {
            return;
        }
        // No plan: a large list is still being previewed (the status says so),
        // and a preview nobody has seen is not applied later either.
        let Some(plan) = self.plan.borrow().clone() else {
            return;
        };
        if !plan.is_valid() || plan.items.iter().all(|item| item.from == item.to) {
            return;
        }
        // Translators: status of the multi-rename tool while it renames.
        self.set_busy(&gettext("Renaming…"));
        let weak = Rc::downgrade(self);
        (self.callbacks.apply)(
            &plan,
            Box::new(move |outcome| {
                let tool = weak.upgrade();
                if let Some(tool) = &tool {
                    tool.renamed(&outcome);
                }
                tool.is_some()
            }),
        );
    }

    /// The rename has ended.
    fn renamed(self: &Rc<Self>, outcome: &RenameOutcome) {
        self.busy.set(false);
        let renamed = outcome.renamed.len();
        if renamed == 0 {
            self.edit_again();
        } else {
            let new: HashSet<&Path> = outcome
                .renamed
                .iter()
                .map(|(from, _)| from.as_path())
                .collect();
            let total = self.mark_rows(|from| Some(new.contains(from)));
            self.set_applied(true);
            self.w::<gtk::Button>("results").set_sensitive(true);
            *self.result.borrow_mut() = (renamed, outcome.list.clone());
            let (title, status) = if renamed == total {
                (
                    ngettext("Renamed 1 item.", "Renamed {n} items.", renamed as u64),
                    ngettext(
                        "Renamed 1 item. Undo it to change the rename.",
                        "Renamed {n} items. Undo it to change the rename.",
                        renamed as u64,
                    ),
                )
            } else {
                // Translators: the multi-rename was stopped; {done} of {n} items have their new names.
                let title = ngettext(
                    "Renamed {done} of 1 item.",
                    "Renamed {done} of {n} items.",
                    total as u64,
                )
                .fill(&[("done", &renamed)]);
                // Translators: {summary} is a sentence such as "Renamed 3 of 10 items."
                let status =
                    gettext("{summary} Undo it to change the rename.").fill(&[("summary", &title)]);
                (title, status)
            };
            self.w::<adw::Banner>("banner").set_title(&title);
            self.set_status(&status);
            // Nothing takes the focus to say it.
            if matches!(outcome.end, RenameEnd::Complete(_)) {
                crate::a11y::announce(&self.content, &status);
            }
        }
        match &outcome.end {
            // The banner says it; "Results…" lists the names.
            RenameEnd::Complete(_) => {}
            RenameEnd::Cancelled => {
                if renamed == 0 {
                    self.set_status(&gettext("The rename was cancelled"));
                }
            }
            RenameEnd::Failed(error) => {
                self.set_status(error);
                self.alert(&gettext("Rename failed"), error);
            }
        }
    }

    /// Says in the rows of the items that the plan changes whether they are renamed,
    /// as `renamed` tells from the old path (`None`: as before). Returns how many
    /// items the plan changes.
    fn mark_rows(&self, renamed: impl Fn(&Path) -> Option<bool>) -> usize {
        let plan = self.plan.borrow();
        let mut count = 0;
        let items = plan.iter().flat_map(|plan| &plan.items);
        for (row, item) in self.preview.rows.borrow_mut().iter_mut().zip(items) {
            if item.from == item.to {
                continue;
            }
            count += 1;
            match renamed(&item.from) {
                Some(true) => {
                    row.status = gettext("Renamed");
                    row.state = RowState::Renamed;
                }
                Some(false) => {
                    // Translators: status of an item of a multi-rename that was stopped before it, or undone in part.
                    row.status = gettext("Not renamed");
                    row.state = RowState::Skipped;
                }
                None => {}
            }
        }
        self.preview.refill();
        count
    }

    pub(super) fn undo_if_possible(self: &Rc<Self>) {
        if !self.busy.get() && (self.callbacks.can_undo)() {
            self.undo();
        }
    }

    pub(super) fn results_if_possible(&self) {
        if self.applied.get() && !self.busy.get() {
            self.show_results();
        }
    }

    fn log_changed(self: &Rc<Self>, undone: bool) {
        if self.busy.get() {
            return;
        }
        if undone && self.applied.get() {
            self.edit_again();
            self.set_status(&gettext("The rename was undone"));
        }
        let can_undo = (self.callbacks.can_undo)();
        self.w::<gtk::Button>("undo").set_sensitive(can_undo);
    }

    /// Undoes the last batch from the tool's button.
    pub(crate) fn undo(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let was_applied = self.applied.get();
        let weak = Rc::downgrade(self);
        let started = (self.callbacks.undo)(Box::new(move |outcome| {
            let tool = weak.upgrade();
            if let Some(tool) = &tool {
                tool.undone(&outcome, was_applied);
            }
            tool.is_some()
        }));
        match started {
            // Translators: status of the multi-rename tool while it undoes the last rename.
            Ok(()) => self.set_busy(&gettext("Undoing the rename…")),
            Err(reason) => self.toast(&reason),
        }
    }

    /// The undo has ended. `was_applied`: a batch was on screen before.
    fn undone(self: &Rc<Self>, outcome: &RenameOutcome, was_applied: bool) {
        self.busy.set(false);
        if let RenameEnd::Complete(report) = &outcome.end {
            let message = report.clone().unwrap_or_default();
            self.edit_again();
            self.toast(&message);
            self.set_status(&message);
            return;
        }
        if was_applied {
            let back: HashSet<&Path> = outcome.restored.iter().map(PathBuf::as_path).collect();
            self.mark_rows(|from| back.contains(from).then_some(false));
            self.set_applied(true);
            self.w::<gtk::Button>("results").set_sensitive(true);
            let left = outcome.renamed.len();
            self.w::<adw::Banner>("banner").set_title(&ngettext(
                "1 item is still renamed.",
                "{n} items are still renamed.",
                left as u64,
            ));
            *self.result.borrow_mut() = (left, outcome.list.clone());
        } else {
            self.edit_again();
        }
        if let RenameEnd::Failed(error) = &outcome.end {
            self.set_status(error);
            self.alert(&gettext("Undo failed"), error);
        } else {
            self.set_status(&ngettext(
                "The undo was cancelled: 1 item is still renamed",
                "The undo was cancelled: {n} items are still renamed",
                outcome.renamed.len() as u64,
            ));
        }
    }

    fn alert(&self, heading: &str, body: &str) {
        let dialog =
            crate::dialogs::question_dialog::QuestionDialog::new(Some(heading), Some(body));
        dialog.add_response("close", &gettext("Close"));
        dialog.set_close_response("close");
        self.present(&dialog);
    }

    /// Shows `dialog` over the tool.
    fn present(&self, dialog: &crate::dialogs::question_dialog::QuestionDialog) {
        dialog.present(Some(&self.content));
    }

    /// The result list of the last batch in a dialog, with a Copy button.
    fn show_results(&self) {
        let (renamed, list) = self.result.borrow().clone();
        let dialog = crate::dialogs::question_dialog::QuestionDialog::new(
            Some(&gettext("Rename complete")),
            Some(&ngettext(
                "Renamed 1 item.",
                "Renamed {n} items.",
                renamed as u64,
            )),
        );
        let view = gtk::TextView::new();
        view.set_editable(false);
        view.set_cursor_visible(false);
        view.set_monospace(true);
        view.set_top_margin(6);
        view.set_bottom_margin(6);
        view.set_left_margin(8);
        view.set_right_margin(8);
        view.buffer().set_text(&list);
        // Translators: the accessible name of the list of old and new names after a multi-rename.
        crate::a11y::label(&view, &gettext("Renamed items"));
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_child(Some(&view));
        scroll.set_has_frame(true);
        scroll.set_min_content_height(160);
        dialog.set_extra_child(Some(&scroll));
        dialog.add_response("copy", &gettext("Copy the list"));
        dialog.add_response("close", &gettext("Close"));
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("close");
        let content = self.content.clone();
        dialog.connect_response(None, move |_, response| {
            if response == "copy" {
                content.clipboard().set_text(&list);
            }
        });
        self.present(&dialog);
    }

    // ----- presets and scripts -----

    fn rename_config(&self) -> lcmd_core::RenameConfig {
        self.window()
            .map(|window| window.config_snapshot().rename)
            .unwrap_or_default()
    }

    fn save_rename_config(&self, config: &lcmd_core::RenameConfig) -> Result<(), String> {
        let window = self.window().ok_or_else(|| gettext("The window is gone"))?;
        window.save_config_setting("rename", config)
    }

    fn update_preset_buttons(&self) {
        let applied = self.applied.get();
        let has_preset = self.current_preset.borrow().is_some();
        if let Some(action) = self.action("delete-preset") {
            action.set_enabled(!applied && has_preset);
        }
        let script = self.w::<gtk::DropDown>("saved_scripts").selected();
        self.w::<gtk::Button>("delete_script")
            .set_sensitive(script > 0);
    }

    fn action(&self, name: &str) -> Option<gio::SimpleAction> {
        self.actions.lookup_action(name).and_downcast()
    }

    fn preset_name(&self) -> Option<String> {
        self.current_preset.borrow().clone()
    }

    /// The text of the selected item of a drop-down over a string list.
    fn selected_name(&self, id: &str) -> Option<String> {
        let dropdown = self.w::<gtk::DropDown>(id);
        if dropdown.selected() == 0 {
            return None;
        }
        dropdown
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .map(|item| item.string().to_string())
    }

    pub(crate) fn script_name(&self) -> Option<String> {
        self.selected_name("saved_scripts")
    }

    /// Refills the list of saved scripts.
    fn refresh_scripts(&self, select: Option<&str>) {
        let config = self.rename_config();
        let first = gettext("None selected");
        let mut all = vec![first.as_str()];
        all.extend(config.script_names());
        let position = select
            .and_then(|name| all.iter().position(|candidate| *candidate == name))
            .unwrap_or(0);
        self.loading.set(true);
        let dropdown = self.w::<gtk::DropDown>("saved_scripts");
        dropdown.set_model(Some(&gtk::StringList::new(&all)));
        dropdown.set_selected(to_u32(position));
        self.loading.set(false);
        self.update_preset_buttons();
    }

    /// Refills the preset menu (after a save or delete), showing `select`.
    fn refresh_presets(&self, select: Option<&str>) {
        let config = self.rename_config();
        let names = config.preset_names();
        let current = select.filter(|name| names.contains(name));
        *self.current_preset.borrow_mut() = current.map(str::to_owned);
        let list = gio::Menu::new();
        let add = |label: &str, target: &str| {
            let item = gio::MenuItem::new(Some(&label.replace('_', "__")), None);
            item.set_action_and_target_value(Some("rename.preset"), Some(&target.to_variant()));
            list.append_item(&item);
        };
        add(DEFAULT_PRESET_NAME, "");
        for name in &names {
            add(name, name);
        }
        let menu = gio::Menu::new();
        menu.append_section(None, &list);
        let manage = gio::Menu::new();
        manage.append(
            Some(&gettext("Save as preset…")),
            Some("rename.save-preset"),
        );
        manage.append(
            Some(&gettext("Delete preset")),
            Some("rename.delete-preset"),
        );
        menu.append_section(None, &manage);
        let button = self.w::<gtk::MenuButton>("presets");
        button.set_menu_model(Some(&menu));
        button.set_label(&current.map_or_else(
            || gettext("_Presets"),
            // Translators: a button; {name} is the preset that is loaded.
            |name| gettext("Preset: {name}").fill(&[("name", &name.replace('_', "__"))]),
        ));
        if let Some(action) = self.action("preset") {
            action.set_state(&current.unwrap_or_default().to_variant());
        }
        self.update_preset_buttons();
    }

    /// The menu choice of a preset (`""`: the default).
    fn choose_preset(self: &Rc<Self>, name: &str) {
        let name = (!name.is_empty()).then_some(name);
        if self.applied.get() || name == self.preset_name().as_deref() {
            return;
        }
        if let Some(name) = name {
            self.load_preset(name);
        } else {
            self.refresh_presets(None);
            self.set_steps(Vec::new());
            self.set_script_text("");
            self.rebuild_now();
        }
    }

    /// Loads the preset `name` into the editor.
    pub(crate) fn load_preset(self: &Rc<Self>, name: &str) {
        let config = self.rename_config();
        match config.load_preset(name) {
            Ok(pipeline) => {
                self.refresh_presets(Some(name));
                self.set_steps(pipeline.steps);
                self.set_script_text(&pipeline.script.unwrap_or_default());
                let saved = config
                    .presets
                    .iter()
                    .find(|preset| preset.name == name)
                    .and_then(|preset| preset.script_name.clone());
                self.refresh_scripts(saved.as_deref());
                self.rebuild_now();
            }
            Err(error) => {
                self.set_status(&error.to_string());
                self.alert(&gettext("The preset cannot be loaded"), &error.to_string());
            }
        }
    }

    /// Saves the steps and the script as the preset `name`; a script that is
    /// the selected saved one is saved by reference.
    pub(crate) fn save_preset_named(self: &Rc<Self>, name: &str) -> Result<(), String> {
        let (pipeline, _) = self.pipeline();
        let mut config = self.rename_config();
        let script_name = self.script_name().filter(|script| {
            config
                .script(script)
                .is_some_and(|source| pipeline.script.as_deref().unwrap_or_default() == source)
        });
        config
            .save_preset(name, &pipeline, script_name.as_deref())
            .map_err(|error| error.to_string())?;
        self.save_rename_config(&config)?;
        self.refresh_presets(Some(name.trim()));
        Ok(())
    }

    fn toasts(&self) -> Option<adw::ToastOverlay> {
        self.toasts.borrow().clone()
    }

    /// Deletes the preset `name`; a toast offers it back.
    pub(crate) fn delete_preset_named(&self, name: &str) -> Result<(), String> {
        let window = self.window().ok_or_else(|| gettext("The window is gone"))?;
        if !self.rename_config().preset_names().contains(&name) {
            // Translators: {name} is the name of a rename preset.
            return Err(gettext("There is no preset named \"{name}\"").fill(&[("name", &name)]));
        }
        if window
            .remove_entry(self.toasts().as_ref(), |config| {
                removal::remove_rename_preset(config, name)
            })
            .is_some()
        {
            self.refresh_presets(None);
        }
        Ok(())
    }

    /// Saves the editor's script as `name`.
    pub(crate) fn save_script_named(self: &Rc<Self>, name: &str) -> Result<(), String> {
        let mut config = self.rename_config();
        config
            .save_script(name, &self.script_text())
            .map_err(|error| error.to_string())?;
        self.save_rename_config(&config)?;
        self.refresh_scripts(Some(name.trim()));
        Ok(())
    }

    /// The presets that cannot be loaded without the saved script `name`,
    /// named in a sentence; `None` when no preset uses it.
    pub(crate) fn delete_script_message(&self, name: &str) -> Option<String> {
        let config = self.rename_config();
        let users = config.presets_using_script(name);
        if users.is_empty() {
            return None;
        }
        let names = users
            .iter()
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        // Translators: {names} is a list of quoted preset names, separated by commas.
        let text = ngettext(
            "The preset {names} uses this script and cannot be loaded until it is saved again.",
            "The presets {names} use this script and cannot be loaded until they are saved again.",
            users.len() as u64,
        );
        Some(text.fill(&[("names", &names)]))
    }

    /// Deletes the saved script `name`; a toast offers it back. The status
    /// line names the presets that cannot be loaded without it.
    pub(crate) fn delete_script_named(&self, name: &str) -> Result<(), String> {
        let window = self.window().ok_or_else(|| gettext("The window is gone"))?;
        let config = self.rename_config();
        if config.script(name).is_none() {
            // Translators: {name} is the name of a saved Rhai script.
            return Err(
                gettext("There is no saved script named \"{name}\"").fill(&[("name", &name)])
            );
        }
        let message = self.delete_script_message(name);
        if window
            .remove_entry(self.toasts().as_ref(), |config| {
                removal::remove_rename_script(config, name)
            })
            .is_some()
        {
            self.refresh_scripts(None);
            if let Some(message) = message {
                self.set_status(&message);
            }
        }
        Ok(())
    }

    /// Lists a preset or script again when its removal is undone.
    fn follow_undo(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        crate::window::removal::on_undone(move |_, removal, restored| {
            let Some(tool) = weak.upgrade() else {
                return false;
            };
            match &removal.item {
                removal::Removed::RenamePreset(_) => {
                    let current = tool.preset_name();
                    tool.refresh_presets(current.as_deref().or(Some(&restored.name)));
                }
                removal::Removed::RenameScript(_) => {
                    let current = tool.script_name();
                    tool.refresh_scripts(current.as_deref().or(Some(&restored.name)));
                }
                _ => {}
            }
            true
        });
    }

    fn report(&self, result: Result<(), String>) {
        if let Err(error) = result {
            self.set_status(&error);
            self.alert(&gettext("The change could not be saved"), &error);
        }
    }

    /// Asks for a name; `done` gets it when the user confirms.
    fn ask_name(&self, heading: &str, body: &str, initial: &str, done: impl Fn(String) + 'static) {
        let dialog =
            crate::dialogs::question_dialog::QuestionDialog::new(Some(heading), Some(body));
        let entry = gtk::Entry::new();
        entry.set_text(initial);
        entry.set_activates_default(true);
        entry.set_placeholder_text(Some(&gettext("Name")));
        dialog.set_extra_child(Some(&entry));
        crate::dialogs::dialog_defaults::initial_focus(&dialog, &entry);
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("save", &gettext("Save"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        dialog.connect_response(None, move |_, response| {
            if response == "save" {
                done(entry.text().to_string());
            }
        });
        self.present(&dialog);
    }

    fn ask_save_preset(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.ask_name(
            &gettext("Save as preset"),
            &gettext(
                "The steps and the script are saved. Steps that are switched off are left out. A preset of the same name is replaced.",
            ),
            &self.preset_name().unwrap_or_default(),
            move |name| {
                if let Some(tool) = weak.upgrade() {
                    let result = tool.save_preset_named(&name);
                    tool.report(result);
                }
            },
        );
    }

    fn delete_preset(self: &Rc<Self>) {
        if let Some(name) = self.preset_name() {
            let result = self.delete_preset_named(&name);
            self.report(result);
            self.w::<gtk::MenuButton>("presets").grab_focus();
        }
    }

    fn ask_save_script(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.ask_name(
            &gettext("Save the script"),
            &gettext("A script of the same name is replaced."),
            &self.script_name().unwrap_or_default(),
            move |name| {
                if let Some(tool) = weak.upgrade() {
                    let result = tool.save_script_named(&name);
                    tool.report(result);
                }
            },
        );
    }

    fn delete_script(self: &Rc<Self>) {
        let Some(name) = self.script_name() else {
            return;
        };
        let result = self.delete_script_named(&name);
        self.report(result);
        self.w::<gtk::DropDown>("saved_scripts").grab_focus();
    }

    // ----- placeholders -----

    /// Inserts a placeholder at the cursor of a mask row.
    fn insert_token(row: &gtk::Entry, token: &str) {
        let back = token
            .find('|')
            .map_or(0, |at| token[at + 1..].chars().count());
        let text = token.replace('|', "");
        let editable = row.upcast_ref::<gtk::Editable>();
        if let Some((start, end)) = editable.selection_bounds() {
            editable.delete_text(start, end);
        }
        let mut position = editable.position();
        editable.insert_text(&text, &mut position);
        let cursor = position - i32::try_from(back).unwrap_or(0);
        row.grab_focus();
        editable.select_region(cursor, cursor);
    }

    fn setup_insert_menus(&self) {
        for (action, row_id, button_id) in [
            ("insert-name", "name_mask", "name_insert"),
            ("insert-ext", "ext_mask", "ext_insert"),
        ] {
            let act = gio::SimpleAction::new(action, Some(glib::VariantTy::STRING));
            let row = self.w::<gtk::Entry>(row_id);
            act.connect_activate(move |_, target| {
                if let Some(token) = target.and_then(glib::Variant::str) {
                    Self::insert_token(&row, token);
                }
            });
            self.actions.add_action(&act);
            let menu = gio::Menu::new();
            for (title, tokens) in PLACEHOLDERS {
                let submenu = gio::Menu::new();
                for (label, token) in *tokens {
                    // A single `_` would be read as a mnemonic and swallowed.
                    let text = gettext(label).replace('_', "__");
                    let item = gio::MenuItem::new(Some(&text), None);
                    item.set_action_and_target_value(
                        Some(&format!("rename.{action}")),
                        Some(&(*token).to_variant()),
                    );
                    submenu.append_item(&item);
                }
                menu.append_submenu(Some(&gettext(title)), &submenu);
            }
            self.w::<gtk::MenuButton>(button_id)
                .set_menu_model(Some(&menu));
        }
    }

    // ----- actions, keys and focus -----

    fn setup_actions(self: &Rc<Self>) {
        let add = |name: &str, run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(tool) = weak.upgrade() {
                    run(&tool);
                }
            });
            self.actions.add_action(&action);
        };
        add("add-step", |tool| tool.step_command(Self::add_step));
        add("duplicate-step", |tool| {
            tool.step_command(Self::duplicate_step);
        });
        add("remove-step", |tool| tool.step_command(Self::remove_step));
        add("step-up", |tool| {
            tool.step_command(|tool| tool.move_step(true));
        });
        add("step-down", |tool| {
            tool.step_command(|tool| tool.move_step(false));
        });
        add("next-step", |tool| tool.cycle_step(1));
        add("previous-step", |tool| tool.cycle_step(-1));
        add("item-up", |tool| tool.move_item(true));
        add("item-down", |tool| tool.move_item(false));
        add("view", |tool| tool.view_item());
        add("edit", |tool| tool.edit_item());
        add("save-preset", |tool| {
            if !tool.applied.get() {
                tool.ask_save_preset();
            }
        });
        add("delete-preset", Self::delete_preset);
        let preset = gio::SimpleAction::new_stateful(
            "preset",
            Some(glib::VariantTy::STRING),
            &"".to_variant(),
        );
        let weak = Rc::downgrade(self);
        preset.connect_activate(move |_, target| {
            if let (Some(tool), Some(name)) = (weak.upgrade(), target.and_then(glib::Variant::str))
            {
                tool.choose_preset(name);
            }
        });
        self.actions.add_action(&preset);
        self.content
            .insert_action_group("rename", Some(&self.actions));
    }

    /// Runs a command of the steps, on the Steps page and while nothing is
    /// applied.
    fn step_command(self: &Rc<Self>, run: fn(&Rc<Self>)) {
        if !self.applied.get() {
            self.show_page("steps");
            run(self);
        }
    }

    fn cycle_step(self: &Rc<Self>, delta: isize) {
        let count = self.steps.borrow().len();
        if count < 2 || self.applied.get() {
            return;
        }
        self.show_page("steps");
        let next = (self.selected_step.get().cast_signed() + delta)
            .rem_euclid(count.cast_signed())
            .cast_unsigned();
        if let Some(row) = self.step_rows.borrow().get(next) {
            self.w::<gtk::ListBox>("steps_list")
                .select_row(Some(&row.row));
        }
    }

    fn show_page(&self, name: &str) {
        self.w::<adw::ViewStack>("stack")
            .set_visible_child_name(name);
    }

    pub(super) fn toggle_page(&self) {
        if self.applied.get() {
            return;
        }
        let script = self
            .w::<adw::ViewStack>("stack")
            .visible_child_name()
            .as_deref()
            == Some("script");
        if script {
            self.show_page("steps");
            self.w::<gtk::Entry>("name_mask").grab_focus();
        } else {
            self.show_page("script");
            self.w::<gtk::TextView>("script_text").grab_focus();
        }
    }

    /// The options of the steps and the divider belong to their page.
    fn page_changed(&self) {
        let script = self
            .w::<adw::ViewStack>("stack")
            .visible_child_name()
            .as_deref()
            == Some("script");
        for id in ["counter_button", "options_button", "add_step"] {
            self.w::<gtk::Widget>(id).set_visible(!script);
        }
        for chip in self.chips.borrow().iter() {
            chip.set_visible(!script);
        }
    }

    fn focus(&self) -> Option<gtk::Widget> {
        self.content.root().and_then(|root| root.focus())
    }

    pub(super) fn editing_text(&self) -> bool {
        self.focus()
            .is_some_and(|focus| focus.is::<gtk::Text>() || focus.is::<gtk::TextView>())
    }

    pub(super) fn in_popover(&self) -> bool {
        self.focus()
            .is_some_and(|focus| focus.ancestor(gtk::Popover::static_type()).is_some())
    }

    pub(super) fn list_has_focus(&self) -> bool {
        self.focus()
            .is_some_and(|focus| focus.is_ancestor(&self.preview.view))
    }

    pub(super) fn preview_show(&self) -> Show {
        self.preview.show_mode()
    }

    pub(super) fn clear_filter(&self) {
        self.w::<gtk::DropDown>("filter").set_selected(0);
    }

    /// Focuses a field of the Steps page (and selects its text).
    pub(super) fn focus_field(&self, id: &str) {
        self.popdown();
        if self.applied.get() {
            return;
        }
        self.show_page("steps");
        self.w::<gtk::Entry>(id).grab_focus();
    }

    pub(super) fn focus_list(&self) {
        self.popdown();
        if self.preview.is_empty() {
            self.w::<gtk::DropDown>("filter").grab_focus();
        } else {
            self.preview.focus();
        }
    }

    fn popdown(&self) {
        for id in ["presets", "counter_button", "options_button"] {
            self.w::<gtk::MenuButton>(id).popdown();
        }
    }

    /// Opens the popover of a menu button or a drop-down.
    pub(super) fn popup(&self, id: &str) {
        let target: gtk::Widget = self.w(id);
        if self.applied.get() && id != "filter" {
            return;
        }
        if id == "counter_button" || id == "options_button" {
            self.show_page("steps");
        }
        self.popdown();
        if let Some(button) = target.downcast_ref::<gtk::MenuButton>() {
            button.popup();
        } else {
            target.grab_focus();
            target.activate();
        }
    }

    pub(super) fn activate(&self, name: &str) {
        let _ = self
            .content
            .activate_action(&format!("rename.{name}"), None);
    }

    fn selected_entry(&self) -> Option<Entry> {
        let index = self.preview.selected_item()?;
        self.entries.borrow().get(index).cloned()
    }

    fn view_item(&self) {
        let (Some(window), Some(entry)) = (self.window(), self.selected_entry()) else {
            return;
        };
        // A viewer in the main window would be behind the window of the tool.
        if !self.inline {
            self.toast(&gettext(
                "Viewing works when Multi-rename is shown in the main window",
            ));
            return;
        }
        self.viewing.set(true);
        crate::viewer::viewer_integration::open_location(&window, &entry.location);
    }

    fn edit_item(&self) {
        if let (Some(window), Some(entry)) = (self.window(), self.selected_entry())
            && let Location::Local(path) = &entry.location
            && path.is_file()
        {
            window.interactions().open_in_editor(path);
        }
    }

    /// The context menu of the list, at the focused row.
    pub(super) fn popup_menu(&self) {
        let at = self
            .focus()
            .and_then(|focus| focus.compute_bounds(&self.preview.view))
            .map(|bounds| {
                #[allow(clippy::cast_possible_truncation)]
                gtk::gdk::Rectangle::new(24, (bounds.y() + bounds.height() / 2.0) as i32, 1, 1)
            });
        self.popup_menu_at(at.unwrap_or_else(|| gtk::gdk::Rectangle::new(24, 24, 1, 1)));
    }

    fn popup_menu_at(&self, at: gtk::gdk::Rectangle) {
        let menu = gio::Menu::new();
        let open = gio::Menu::new();
        open.append(Some(&gettext("View")), Some("rename.view"));
        open.append(Some(&gettext("Edit")), Some("rename.edit"));
        menu.append_section(None, &open);
        let order = gio::Menu::new();
        order.append(Some(&gettext("Move up")), Some("rename.item-up"));
        order.append(Some(&gettext("Move down")), Some("rename.item-down"));
        menu.append_section(None, &order);
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        // The menu's parent is the box around the list: a
        // `ColumnView` does not resize its popovers, so the menu kept the
        // height it had before its items were styled and cut off the last one.
        let view = self.preview.view.clone().upcast::<gtk::Widget>();
        let holder = view
            .ancestor(gtk::Box::static_type())
            .unwrap_or_else(|| view.clone());
        let origin = gtk::graphene::Point::new(0.0, 0.0);
        #[allow(clippy::cast_possible_truncation)]
        let (left, top) = view
            .compute_point(&holder, &origin)
            .map_or((0, 0), |point| (point.x() as i32, point.y() as i32));
        popover.set_parent(&holder);
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
            at.x() + left,
            at.y() + top,
            at.width(),
            at.height(),
        )));
        popover.connect_closed(|popover| {
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        popover.popup();
    }

    /// Enter moves on to the next field (never renames), Down goes to the
    /// list, Esc clears the filter of the list first.
    fn setup_fields(self: &Rc<Self>) {
        const FIELDS: [&str; 4] = ["name_mask", "ext_mask", "search", "replace"];
        for (position, id) in FIELDS.iter().enumerate() {
            let entry = self.w::<gtk::Entry>(id);
            let weak = Rc::downgrade(self);
            entry.connect_activate(move |_| {
                if let Some(tool) = weak.upgrade() {
                    match FIELDS.get(position + 1) {
                        Some(next) => tool.focus_field(next),
                        None => tool.focus_list(),
                    }
                }
            });
            let keys = gtk::EventControllerKey::new();
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, modifiers| {
                let held = modifiers & gtk::accelerator_get_default_mod_mask();
                let Some(tool) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if !held.is_empty() {
                    return glib::Propagation::Proceed;
                }
                match key {
                    gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down => tool.focus_list(),
                    gtk::gdk::Key::Escape if tool.preview_show() != Show::All => {
                        tool.clear_filter();
                    }
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            });
            // On the text itself, so that its completion list comes first.
            if let Some(text) = entry.delegate() {
                text.upcast::<gtk::Widget>().add_controller(keys);
            }
        }
    }

    fn setup_list(self: &Rc<Self>) {
        if let Some(sorter) = self
            .preview
            .view
            .sorter()
            .and_downcast::<gtk::ColumnViewSorter>()
        {
            let weak = Rc::downgrade(self);
            sorter.connect_changed(move |sorter, _| {
                if let Some(tool) = weak.upgrade() {
                    tool.header_clicked(sorter);
                }
            });
        }
        // The right button opens the menu of the row under it.
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(tool) = weak.upgrade() else { return };
            let view = &tool.preview.view;
            let Some(mut widget) = view.pick(x, y, gtk::PickFlags::DEFAULT) else {
                return;
            };
            // The header has no menu.
            while widget.type_().name() != "GtkColumnViewRowWidget" {
                match widget.parent() {
                    Some(parent) => widget = parent,
                    None => return,
                }
            }
            widget.grab_focus();
            let _ = widget.activate_action(
                "list.select-item",
                Some(&(u32::MAX, false, false).to_variant()),
            );
            gesture.set_state(gtk::EventSequenceState::Claimed);
            #[allow(clippy::cast_possible_truncation)]
            tool.popup_menu_at(gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1));
        });
        self.preview.view.add_controller(click);
    }

    // ----- construction -----

    #[allow(clippy::too_many_lines)]
    fn setup_signals(self: &Rc<Self>) {
        for id in ["name_mask", "ext_mask", "search", "replace"] {
            hook!(self, self.w::<gtk::Entry>(id), connect_changed, |tool| {
                tool.editor_changed();
            });
        }
        for id in ["regex", "case_sensitive"] {
            hook!(
                self,
                self.w::<gtk::ToggleButton>(id),
                connect_toggled,
                |tool| tool.editor_changed()
            );
        }
        for id in [
            "substitute",
            "first_only",
            "search_extension",
            "ext_replace",
        ] {
            hook!(
                self,
                self.w::<adw::SwitchRow>(id),
                connect_active_notify,
                |tool| tool.editor_changed()
            );
        }
        hook!(
            self,
            self.w::<adw::ComboRow>("case_mode"),
            connect_selected_notify,
            |tool| tool.editor_changed()
        );
        for id in ["counter_start", "counter_step", "counter_digits"] {
            hook!(
                self,
                self.w::<adw::SpinRow>(id),
                connect_value_notify,
                |tool| tool.editor_changed()
            );
        }
        hook!(
            self,
            self.w::<gtk::TextView>("script_text").buffer(),
            connect_changed,
            |tool| tool.schedule()
        );
        {
            let weak = Rc::downgrade(self);
            self.w::<gtk::ListBox>("steps_list")
                .connect_row_selected(move |_, row| {
                    let (Some(tool), Some(row)) = (weak.upgrade(), row) else {
                        return;
                    };
                    if !tool.loading.get() {
                        tool.select_step(usize::try_from(row.index()).unwrap_or(0));
                    }
                });
        }
        for (id, action) in [
            ("duplicate_step", Self::duplicate_step as fn(&Rc<Self>)),
            ("remove_step", Self::remove_step),
            ("step_up", |tool| tool.move_step(true)),
            ("step_down", |tool| tool.move_step(false)),
            ("item_up", |tool| tool.move_item(true)),
            ("item_down", |tool| tool.move_item(false)),
            ("save_script", Self::ask_save_script),
            ("delete_script", Self::delete_script),
            ("rename", Self::apply),
            ("undo", Self::undo),
            ("results", |tool| tool.show_results()),
        ] {
            hook!(self, self.w::<gtk::Button>(id), connect_clicked, |tool| {
                action(&tool);
            });
        }
        let add_step = self.w::<adw::SplitButton>("add_step");
        hook!(self, add_step, connect_clicked, |tool| tool
            .step_command(Self::add_step));
        let menu = gio::Menu::new();
        menu.append(
            Some(&gettext("Duplicate this step")),
            Some("rename.duplicate-step"),
        );
        add_step.set_menu_model(Some(&menu));
        hook!(
            self,
            self.w::<adw::Banner>("banner"),
            connect_button_clicked,
            |tool| {
                tool.undo();
            }
        );
        hook!(
            self,
            self.w::<gtk::DropDown>("filter"),
            connect_selected_notify,
            |tool| {
                let position = tool.w::<gtk::DropDown>("filter").selected();
                tool.preview.set_show(Show::from_position(position));
                tool.update_move_buttons();
                tool.show_list_page();
            }
        );
        hook!(
            self,
            self.w::<adw::ViewStack>("stack"),
            connect_visible_child_notify,
            |tool| tool.page_changed()
        );
        hook!(
            self,
            self.w::<gtk::DropDown>("sort_key"),
            connect_selected_notify,
            |tool| {
                if !tool.loading.get() {
                    tool.resort();
                }
            }
        );
        hook!(
            self,
            self.w::<gtk::ToggleButton>("sort_descending"),
            connect_toggled,
            |tool| {
                if !tool.loading.get() {
                    tool.resort();
                }
            }
        );
        hook!(
            self,
            self.w::<gtk::DropDown>("saved_scripts"),
            connect_selected_notify,
            |tool| {
                tool.update_preset_buttons();
                if !tool.loading.get() {
                    let source = tool
                        .script_name()
                        .and_then(|name| tool.rename_config().script(&name).map(str::to_owned));
                    if let Some(source) = source {
                        tool.set_script_text(&source);
                        tool.rebuild_now();
                    }
                }
            }
        );
    }
}

#[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
pub(crate) fn open(parent: &LcmdWindow, entries: Vec<Entry>, callbacks: Callbacks) {
    let builder =
        gtk::Builder::from_resource("/io/github/mrgryzon/lcmd/ui/generated/multi_rename.ui");
    let window = find::<gtk::Window>(&builder, "multi_rename_window");
    crate::dialogs::popover_keys::space_activates_rows(&find(&builder, "options_popover"));
    let inline = crate::window::inline_host::inline_wanted(
        parent.config_snapshot().tool_windows.multi_rename,
    );
    if inline && crate::window::inline_host::is_active(parent, PAGE_ID) {
        // One multi-rename at a time.
        window.destroy();
        crate::window::inline_host::focus_page(parent, PAGE_ID);
        return;
    }
    if !inline {
        window.set_transient_for(Some(parent));
    }
    let Some(content) = window.child() else {
        return;
    };
    let rows = entries
        .iter()
        .map(|entry| {
            let name = entry.name.to_string_lossy().into_owned();
            RowView {
                old: name.clone(),
                new: name,
                status: gettext("Unchanged"),
                state: RowState::Unchanged,
                directory: matches!(entry.kind, EntryKind::Dir),
            }
        })
        .collect();
    let preview = Preview::new(&find::<gtk::ColumnView>(&builder, "preview"), rows);
    let mut editors = vec![(
        "script_text",
        crate::dialogs::script_editor::attach_script(
            &find::<gtk::TextView>(&builder, "script_text"),
            lcmd_core::script::Context::RenameScript,
        ),
    )];
    for id in ["name_mask", "ext_mask"] {
        if let Some(attached) = crate::dialogs::script_editor::attach_mask(
            &find::<gtk::Entry>(&builder, id),
            lcmd_core::script::Context::Mask,
        ) {
            editors.push((id, attached));
        }
    }
    let tool = Rc::new(Tool {
        parent: parent.downgrade(),
        builder: builder.clone(),
        content: content.clone(),
        toasts: RefCell::default(),
        callbacks,
        registry: parent.registry(),
        inline,
        given: entries.clone(),
        entries: RefCell::new(Arc::new(entries)),
        steps: RefCell::new(vec![StepState::new(RenameSpec::default())]),
        selected_step: Cell::new(0),
        loading: Cell::new(false),
        preview,
        plan: RefCell::new(None),
        error: RefCell::new(None),
        pending: RefCell::new(None),
        revision: Cell::new(0),
        computing: Cell::new(false),
        media: RefCell::new(MediaCache::default()),
        reading: RefCell::new(None),
        fields: RefCell::default(),
        current_preset: RefCell::new(None),
        chips: RefCell::new(Vec::new()),
        viewing: Cell::new(false),
        actions: gio::SimpleActionGroup::new(),
        myself: RefCell::new(std::rc::Weak::new()),
        step_rows: RefCell::new(Vec::new()),
        applied: Cell::new(false),
        busy: Cell::new(false),
        result: RefCell::new((0, String::new())),
        editors,
    });
    // The completions show the values of the selected item.
    let side = parent.active();
    for (_, editor) in &tool.editors {
        let (weak, window) = (Rc::downgrade(&tool), parent.downgrade());
        editor.set_source(move || {
            let mut sample = crate::dialogs::script_editor::Sample::default();
            if let Some(info) = window.upgrade().and_then(|w| w.panel_fs_info(side)) {
                sample.declared = Arc::clone(&info.properties);
            }
            let plugin_fields = fields::store().descriptors();
            if !plugin_fields.is_empty() {
                sample.declared = sample
                    .declared
                    .iter()
                    .cloned()
                    .chain(plugin_fields)
                    .collect();
            }
            sample.entry = weak.upgrade().and_then(|tool| {
                tool.selected_entry()
                    .or_else(|| tool.entries.borrow().first().cloned())
                    .map(Arc::new)
            });
            sample
        });
    }
    *tool.myself.borrow_mut() = Rc::downgrade(&tool);
    tool.setup_actions();
    tool.setup_insert_menus();
    tool.refresh_presets(None);
    tool.refresh_scripts(None);
    tool.rebuild_steps_list();
    tool.select_step(0);
    tool.setup_signals();
    tool.setup_fields();
    tool.setup_list();
    crate::tools::multi_rename_keys::install(&tool.content, &tool, parent);
    // A batch renamed after a removal is undone before the removal.
    let weak = Rc::downgrade(&tool);
    accept_undo_key_or(parent, &tool.content, move |window, since| {
        let newer = window.try_operations().is_some_and(|operations| {
            operations.journal_newest(lcmd_core::undo::Action::MultiRename) > since
        });
        if newer && let Some(tool) = weak.upgrade() {
            tool.undo_if_possible();
        }
        newer
    });
    tool.follow_undo();
    crate::tools::multi_rename_split::install(
        &tool.w::<gtk::Paned>("paned"),
        &tool.w::<adw::ViewStack>("stack"),
    );
    let labels = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    for id in [
        "name_label",
        "extension_label",
        "search_label",
        "replace_label",
    ] {
        labels.add_widget(&tool.w::<gtk::Widget>(id));
    }
    let narrow = tool.w::<adw::Breakpoint>("narrow");
    for (signal, compact) in [("apply", true), ("unapply", false)] {
        let weak = Rc::downgrade(&tool);
        narrow.connect_local(signal, false, move |_| {
            if let Some(tool) = weak.upgrade() {
                tool.preview.set_compact(compact);
            }
            None
        });
    }
    crate::a11y::name_controls(&tool.content);
    // A drop-down is otherwise read as the item it shows.
    for (id, name) in [("filter", gettext("Show")), ("sort_key", gettext("Order"))] {
        crate::a11y::label(&tool.widget::<gtk::DropDown>(id), &name);
    }
    tool.rebuild_now();
    let can_undo = (tool.callbacks.can_undo)();
    tool.w::<gtk::Button>("undo").set_sensitive(can_undo);
    OPEN.with(|open| {
        let mut open = open.borrow_mut();
        open.retain(|other| other.strong_count() > 0);
        open.push(Rc::downgrade(&tool));
    });
    // The tool lives as long as its page or window: the widgets only hold weak
    // references, so dropping this owner frees it.
    let owner = Rc::new(RefCell::new(Some(Rc::clone(&tool))));
    let close = tool.w::<gtk::Button>("cancel");
    if inline {
        // The page has its back button; only the window needs Close.
        close.set_visible(false);
        {
            let parent = parent.downgrade();
            close.connect_clicked(move |_| {
                if let Some(parent) = parent.upgrade() {
                    crate::window::inline_host::request_close(&parent, PAGE_ID);
                }
            });
        }
        let Some(content) = crate::window::inline_host::take_content(&window) else {
            return;
        };
        let focus = Rc::downgrade(&tool);
        crate::window::inline_host::push(
            parent,
            crate::window::inline_host::InlinePage {
                id: PAGE_ID,
                name: n_!("Multi-rename"),
                title: crate::window::inline_host::PageTitle::simple(&gettext("Multi-rename")),
                content,
                on_close: Rc::new(move || {
                    owner.borrow_mut().take();
                }),
                confirm_close: None,
                on_focus: Some(Rc::new(move || {
                    if let Some(tool) = focus.upgrade() {
                        if tool.viewing.replace(false) || tool.applied.get() {
                            tool.focus_list();
                        } else {
                            tool.w::<gtk::Entry>("name_mask").grab_focus();
                        }
                    }
                })),
                // No default: Enter in a field must not rename.
                default_widget: None,
                close_keys: crate::window::inline_host::escape_key,
                escape_anywhere: true,
                alt_left_back: true,
            },
        );
        crate::window::inline_host::focus_page(parent, PAGE_ID);
    } else {
        {
            let window = window.downgrade();
            close.connect_clicked(move |_| {
                if let Some(window) = window.upgrade() {
                    window.close();
                }
            });
        }
        window.connect_destroy(move |_| {
            owner.borrow_mut().take();
        });
        let keys = gtk::EventControllerKey::new();
        {
            let window = window.downgrade();
            keys.connect_key_pressed(move |_, key, _, modifiers| {
                if crate::window::inline_host::escape_key(key, modifiers)
                    && let Some(window) = window.upgrade()
                {
                    window.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        window.add_controller(keys);
        // Put the content in again: the menus built before it got its
        // actions do not see them otherwise (the page is reparented anyway).
        window.set_child(None::<&gtk::Widget>);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&tool.content));
        window.set_child(Some(&toasts));
        {
            // What the window still offers goes to the main window with it.
            let (parent, toasts) = (parent.downgrade(), toasts.downgrade());
            window.connect_close_request(move |_| {
                if let (Some(parent), Some(toasts)) = (parent.upgrade(), toasts.upgrade()) {
                    parent.carry_toasts(&toasts);
                }
                glib::Propagation::Proceed
            });
        }
        *tool.toasts.borrow_mut() = Some(toasts);
        window.present();
        tool.w::<gtk::Entry>("name_mask").grab_focus();
    }
}
