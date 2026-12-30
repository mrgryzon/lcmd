#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod paste_content;
pub(crate) mod policy_ui;

mod announce;
mod archive_jobs;
mod copy_here;
mod delete;
pub(crate) mod destination;
mod failure_details;
mod install;
mod job_route;
mod jobs;
mod multi_rename_jobs;
mod names;
mod plugin_command;
mod questions;
mod shared;
mod smoke;
mod stall;
#[cfg(test)]
mod test_hooks;
#[cfg(test)]
#[path = "tests/unit_tests.rs"]
mod tests;
mod transfer;
mod unpack_batch;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{
    ConflictPolicy, EntryKey, JobId, JobPhase, JobProgress, JobState, Location, Mask, Msg,
    Operation, Outcome, Route, Side, VfsRegistry,
};
use libadwaita as adw;

pub(crate) use self::shared::AppJobs;
pub use self::smoke::{ScreenshotScenario, Smoke};
use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext, ngettext, pgettext};
use crate::window::LcmdWindow;
pub(crate) use multi_rename_jobs::{RenameDone, RenameEnd, RenameOutcome};

mod checksum_dialog;
mod coding_dialog;
pub(crate) mod conflict_choice;
mod duplicates;
mod new_disk_image;
mod pack_dialog;
mod quick_dialogs;
mod split_dialog;
mod undo;
pub(crate) mod unfinished;

// Independent facts about a job, not states of one machine.
#[allow(clippy::struct_excessive_bools)]
struct Job {
    /// The window the job was started from; its questions, progress and
    /// notices go there (to the active main window once it is closed).
    origin: glib::WeakRef<LcmdWindow>,
    /// What the job is called while it runs or is paused, and when it was
    /// cancelled: the action ("Delete").
    title: String,
    /// What its result is called when it ends otherwise ("Deleted").
    result_title: String,
    side: Side,
    directory: Location,
    keys: Vec<EntryKey>,
    /// The sources of a move by drop or paste, which have no keys: the results
    /// lists that show them drop their rows.
    moved: Vec<Location>,
    marks: Vec<EntryKey>,
    select: Option<Location>,
    progress: JobProgress,
    paused: bool,
    /// The last state the job manager reported (queued until it starts).
    state: JobState,
    sync_roots: Option<(Location, Location)>,
    /// No completion toast when the job succeeds (attribute changes).
    quiet_success: bool,
    /// A rename of one item: its message replaces that of the rename before.
    renames: bool,
    /// Escape in the progress window cancels the job.
    escape_cancels: bool,
    /// What the job skips, it skips because the user said so (a copy, move or
    /// delete of files; unpacking also skips what is not safe to create).
    skips_are_answers: bool,
    /// For such a job: what it was given, and what its message starts with
    /// when every one of them was skipped, so nothing was done.
    all_skipped: Option<AllSkipped>,
    started: Instant,
    /// When the progress last got anywhere (see [`stall`]).
    advanced: Instant,
    /// Where the job writes, to name the server a stalled transfer waits for.
    destination: Option<Location>,
    /// Where the toast's Show button takes the user (None: no button).
    show: Option<ShowTarget>,
    /// The archive file the job rewrites: panels inside it refresh when it ends.
    archive: Option<std::path::PathBuf>,
    /// What the job did that can be undone; filed in the journal when it ends.
    recorder: lcmd_core::undo::UndoRecorder,
    /// For an undo job: the journal entry it reverses and its per-step results.
    undo: Option<(u64, lcmd_core::undo::UndoReport)>,
    /// The item count the summary toast names, when it is not the number of keys.
    count: Option<usize>,
    /// Cancelled, its message says how many items it had done (undo, restore).
    says_progress: bool,
    /// Where from and where to, for the job list.
    route: Option<job_route::RouteText>,
    /// An archive's own folder, to put the cursor on in a panel that shows
    /// the folder it is in.
    reveal: Option<Location>,
}

/// The widgets of one row of the job list.
struct JobRow {
    /// (paused, queued) when the row was built.
    signature: (bool, bool),
    open: gtk::Button,
    status: gtk::Label,
    bar: gtk::ProgressBar,
}

/// The directory the Show button navigates to, and the item to put the cursor on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ShowTarget {
    directory: Location,
    select: Option<Location>,
}

impl ShowTarget {
    /// Result location `path` (a file or directory that now exists).
    fn item(path: &Path) -> Option<Self> {
        Some(Self {
            directory: Location::local(path.parent()?),
            select: Some(Location::local(path)),
        })
    }

    /// The destination of a copy or move of `sources`: a directory (cursor on
    /// the first copied item) or, for a single item, the new path itself.
    /// `is_dir` says which; the caller knows, and nothing is looked at here.
    fn transfer(sources: &[Location], destination: &Location, is_dir: bool) -> Self {
        let Location::Local(path) = destination else {
            return Self {
                directory: destination.clone(),
                select: None,
            };
        };
        if !is_dir
            && sources.len() == 1
            && let Some(shown) = Self::item(path)
        {
            return shown;
        }
        let select = sources
            .first()
            .and_then(|source| match source {
                Location::Local(source) => source.file_name(),
                _ => None,
            })
            .map(|name| Location::local(path.join(name)));
        Self {
            directory: destination.clone(),
            select,
        }
    }
}

/// Open/closed latch a job waits on before running; see
/// `Operations::start_gate`.
#[derive(Clone, Default)]
struct StartGate(Arc<(Mutex<bool>, Condvar)>);

impl StartGate {
    fn open(&self) {
        let (lock, condvar) = &*self.0;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        condvar.notify_all();
    }

    fn wait(&self, ctx: &lcmd_core::jobs::JobCtx) {
        let (lock, condvar) = &*self.0;
        let mut open = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*open && !ctx.is_cancelled() {
            open = condvar
                .wait_timeout(open, Duration::from_millis(100))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

/// See `Job::all_skipped`.
struct AllSkipped {
    sources: Vec<Location>,
    title: String,
}

impl AllSkipped {
    /// Whether all of the job's items are in `skipped`; there can be very many.
    fn covered_by(&self, skipped: &[Location]) -> bool {
        if self.sources.is_empty() || skipped.len() < self.sources.len() {
            return false;
        }
        let skipped: std::collections::HashSet<&Location> = skipped.iter().collect();
        self.sources.iter().all(|source| skipped.contains(source))
    }
}

/// Forwards to the real operation once the optional start gate is open.
struct Gated<T> {
    inner: T,
    gate: Option<StartGate>,
    /// Told what the job replaced, whatever its operation is.
    recorder: lcmd_core::undo::UndoRecorder,
}

impl<T: Operation> Operation for Gated<T> {
    fn kind(&self) -> lcmd_core::jobs::JobKind {
        self.inner.kind()
    }

    fn locations(&self) -> Option<Vec<Location>> {
        self.inner.locations()
    }

    fn route(&self) -> Option<Route> {
        self.inner.route()
    }

    fn sources(&self) -> &[Location] {
        self.inner.sources()
    }

    fn batch(&self) -> Option<lcmd_core::JobBatch> {
        self.inner.batch()
    }

    fn plan(
        &mut self,
        ctx: &lcmd_core::jobs::JobCtx,
    ) -> Result<lcmd_core::jobs::Plan, lcmd_core::VfsError> {
        self.inner.plan(ctx)
    }

    fn run(&mut self, ctx: &mut lcmd_core::jobs::JobCtx) -> Outcome {
        if let Some(gate) = &self.gate {
            gate.wait(ctx);
        }
        let outcome = self.inner.run(ctx);
        // Also after a Cancel or a failure: what was replaced until then counts.
        self.recorder.replaced(ctx.take_replaced());
        outcome
    }

    fn set_undo(&mut self, recorder: lcmd_core::undo::UndoRecorder) {
        self.recorder = recorder.clone();
        self.inner.set_undo(recorder);
    }

    fn set_comment_sync(&mut self, sync: lcmd_core::comments::CommentSync) {
        self.inner.set_comment_sync(sync);
    }
}

struct Transfer<O> {
    operation: O,
    directory_target: Option<Location>,
}

impl<O: Operation> Operation for Transfer<O> {
    fn kind(&self) -> lcmd_core::jobs::JobKind {
        self.operation.kind()
    }

    fn locations(&self) -> Option<Vec<Location>> {
        self.operation.locations()
    }

    fn route(&self) -> Option<Route> {
        self.operation.route()
    }

    fn sources(&self) -> &[Location] {
        self.operation.sources()
    }

    fn batch(&self) -> Option<lcmd_core::JobBatch> {
        self.operation.batch()
    }

    fn plan(
        &mut self,
        ctx: &lcmd_core::jobs::JobCtx,
    ) -> Result<lcmd_core::jobs::Plan, lcmd_core::VfsError> {
        if let Some(target) = &self.directory_target {
            let entry = ctx
                .registry
                .resolve(target)
                .stat_with_cancel(target, &ctx.cancel)?;
            if !entry.is_dir() {
                return Err(lcmd_core::VfsError::Io {
                    location: target.to_string(),
                    source: std::io::Error::other(gettext(
                        "destination must be a folder for multiple items",
                    )),
                });
            }
        }
        self.operation.plan(ctx)
    }

    fn run(&mut self, ctx: &mut lcmd_core::jobs::JobCtx) -> Outcome {
        self.operation.run(ctx)
    }

    fn set_undo(&mut self, recorder: lcmd_core::undo::UndoRecorder) {
        self.operation.set_undo(recorder);
    }

    fn set_comment_sync(&mut self, sync: lcmd_core::comments::CommentSync) {
        self.operation.set_comment_sync(sync);
    }
}

/// What [`Operations::after_next_success`] runs.
pub(crate) type OnSuccess = Box<dyn FnOnce()>;
/// What [`Operations::after_next_failure`] runs, with the reason.
pub(crate) type OnFailure = Box<dyn FnOnce(&str)>;

/// The operations of one main window: its dialogs and histories of what is being
/// typed. The job queue and everything keyed to its jobs is the application's
/// ([`AppJobs`], reached by dereferencing).
pub struct Operations {
    window: glib::WeakRef<LcmdWindow>,
    shared: Rc<AppJobs>,
    progress: RefCell<Option<(JobId, gtk::Window)>>,
    /// The widgets of each row of this window's job list, to update them in place.
    job_rows: RefCell<BTreeMap<JobId, JobRow>>,
    form: glib::WeakRef<adw::Dialog>,
    alert: glib::WeakRef<QuestionDialog>,
    /// Item count for the summary toast of the next submitted job.
    next_count: Cell<Option<usize>>,
    /// The [`Job::moved`] of the next submitted job.
    next_moved: RefCell<Vec<Location>>,
    /// The next submitted job leaves comments where they are (a copy that is
    /// only there to be opened).
    next_without_comments: Cell<bool>,
    /// The route of the next submitted job, where the operation cannot tell it.
    next_route: RefCell<Option<Route>>,
    /// Forces the userspace copy loop whatever `file_ops.native_copy` says.
    /// Self-test scenarios set it (in memory only, never saved) so a copy of a
    /// huge sparse file cannot finish instantly via reflink/`copy_file_range`.
    force_userspace_copy: Cell<bool>,
    /// While set, newly submitted jobs park on this gate before they run
    /// (self-test scenarios only), so a UI action such as Pause is guaranteed
    /// to reach a job that has not already finished.
    start_gate: RefCell<Option<StartGate>>,
    /// Show target for the next submitted job (consumed by `submit_with`).
    next_show: RefCell<Option<ShowTarget>>,
    next_archive: RefCell<Option<std::path::PathBuf>>,
    /// To run when the next submitted job has succeeded.
    next_success: RefCell<Option<OnSuccess>>,
    next_failure: RefCell<Option<OnFailure>>,
    /// The `verify` flag of the most recently submitted copy or move.
    #[cfg(test)]
    last_verify: Cell<Option<bool>>,
    /// The `follow_symlinks` flag of the most recently submitted copy or move.
    #[cfg(test)]
    last_follow_symlinks: Cell<Option<bool>>,
    /// The copy buffer (bytes) of the most recently submitted copy or move.
    #[cfg(test)]
    last_buffer_size: Cell<usize>,
}

impl std::ops::Deref for Operations {
    type Target = AppJobs;

    fn deref(&self) -> &AppJobs {
        &self.shared
    }
}

/// The two names of a job: the action, shown while it runs or is paused and
/// when it did not succeed (cancelled, failed, incomplete, no matching files),
/// and the result, shown when it succeeded.
pub(super) struct JobName {
    action: String,
    result: String,
}

impl JobName {
    fn new(action: String, result: String) -> Self {
        Self { action, result }
    }

    /// A name that says what the job does and what it did alike.
    fn same(name: String) -> Self {
        Self::new(name.clone(), name)
    }
}

/// The result summary of a copy or move whose files were read back and compared
/// with the originals (`file_ops.verify_after_copy`). While it runs, it is
/// called what any copy or move is called.
fn verified_title(moving: bool) -> String {
    if moving {
        // Translators: the result of a finished move job whose files were verified, followed by a count, e.g. "Moved and verified items · 3 items".
        gettext("Moved and verified items")
    } else {
        // Translators: the result of a finished copy job whose files were verified, followed by a count, e.g. "Copied and verified items · 3 items".
        gettext("Copied and verified items")
    }
}

/// Whether `name` can be the new name of a single entry.
pub(crate) fn valid_new_name(name: &str) -> bool {
    !(name.is_empty() || name.contains(['/', '\\']) || name == "." || name == "..")
}

/// Whether every one of `entries` (the rows of a virtual folder) is on a file
/// system that has a trash. One check per folder the entries are in.
fn entries_can_be_trashed(registry: &VfsRegistry, entries: &[Arc<lcmd_core::Entry>]) -> bool {
    let mut checked: Vec<Location> = Vec::new();
    entries.iter().all(|entry| {
        let Some(folder) = lcmd_core::parent_location(&entry.location) else {
            return false;
        };
        if checked.contains(&folder) {
            return true;
        }
        let allowed = lcmd_core::policy::check(
            lcmd_core::FsOperation::Trash,
            &lcmd_core::OpContext::at(&registry.info(&folder)),
        )
        .is_ok();
        if allowed {
            checked.push(folder);
        }
        allowed
    })
}

/// Whether F8 / Shift+F8 starts the delete without a dialog. Only a trash move
/// (recoverable) may skip it: Shift+F8 and anything that cannot be trashed
/// (remote, archive members) are irreversible and always ask.
fn delete_skips_confirmation(confirm_delete: bool, permanent: bool, can_trash: bool) -> bool {
    !confirm_delete && !permanent && can_trash
}

/// The archives Alt+F9 unpacks: every marked (or, without marks, the current)
/// local file that is an archive (by name, or a disk image by content), and how
/// many other files were skipped, so a selection that mixes archives and other
/// files unpacks the archives. Folders are neither.
pub(crate) fn archives_to_unpack(
    vfs: &lcmd_core::vfs::ArchiveVfs,
    entries: &[Arc<lcmd_core::Entry>],
) -> (Vec<PathBuf>, usize) {
    let files = entries.iter().filter_map(|entry| match &entry.location {
        Location::Local(path) if !entry.is_dir() => Some(path.clone()),
        _ => None,
    });
    pick_archives(vfs, files)
}

/// The archives among `files` and how many others there are. The volumes of
/// a multipart archive are one archive, unpacked once through its main
/// volume (whichever of its volumes are marked).
fn pick_archives(
    vfs: &lcmd_core::vfs::ArchiveVfs,
    files: impl IntoIterator<Item = PathBuf>,
) -> (Vec<PathBuf>, usize) {
    let (archives, others): (Vec<PathBuf>, Vec<PathBuf>) = files.into_iter().partition(|path| {
        path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            vfs.is_plugin_name(&name) || lcmd_core::vfs::archive::is_archive_file(&name, Some(path))
        })
    });
    let mut unique = Vec::with_capacity(archives.len());
    for archive in archives {
        let archive = lcmd_core::vfs::archive::volumes::main_volume(&archive).unwrap_or(archive);
        if !unique.contains(&archive) {
            unique.push(archive);
        }
    }
    (unique, others.len())
}

/// Whether Alt+F9 has something to unpack: the same decision the command makes
/// (the command palette greys it out otherwise).
pub(crate) fn unpack_available(window: &LcmdWindow) -> bool {
    let side = window.active();
    let entries = window.operation_entries(side);
    if lcmd_core::ops::archive::archive_container(&window.location(side)).is_some() {
        return !entries.is_empty();
    }
    !archives_to_unpack(&window.registry().archives(), &entries)
        .0
        .is_empty()
}

/// How many names of skipped items a completion message lists.
const SKIPPED_NAMES_SHOWN: usize = 3;

impl Operations {}

fn format_metadata(metadata: Option<&str>) -> String {
    let Some(metadata) = metadata else {
        return gettext("Metadata unavailable");
    };
    // A folder comes without a size.
    let (size, modified) = if let Some(modified) = metadata.strip_prefix("Modified ") {
        (None, modified)
    } else if let Some((size, modified)) = metadata.split_once(" · Modified ") {
        (Some(size), modified)
    } else {
        return metadata.into();
    };
    // The core sends exact bytes ("1500 bytes"); show them in the configured format.
    let date = modified
        .strip_suffix(" (Unix time)")
        .and_then(|seconds| seconds.parse::<i64>().ok())
        .and_then(crate::appearance::date_format::format_unix)
        .unwrap_or_else(|| {
            if modified == "unknown" {
                gettext("unknown")
            } else {
                modified.to_owned()
            }
        });
    let Some(size) = size else {
        // Translators: folder information in the conflict dialog; {date} is the modification date.
        return gettext("Modified {date}").fill(&[("date", &date)]);
    };
    let size = size
        .strip_suffix(" bytes")
        .and_then(|bytes| bytes.parse::<u64>().ok())
        .map_or_else(|| size.to_owned(), crate::appearance::size_format::format);
    // Translators: file information in the conflict dialog; {size} is a size such as "1.5 MB", {date} the modification date.
    gettext("{size} · Modified {date}").fill(&[("size", &size), ("date", &date)])
}

/// The policies the Copy and Move dialog offers, in the order of its choice.
const COPY_POLICIES: &[ConflictPolicy] = &[
    ConflictPolicy::Ask,
    ConflictPolicy::Skip,
    ConflictPolicy::Overwrite,
    ConflictPolicy::OverwriteOlder,
    ConflictPolicy::OverwriteSmaller,
    ConflictPolicy::OverwriteLarger,
    ConflictPolicy::SkipSame,
    ConflictPolicy::AutoRename,
    ConflictPolicy::RenameExisting,
];

/// The policies the unpack dialog offers: unpacking carries out the basic
/// ones only (the size rules and renaming the existing file are for copies).
const UNPACK_POLICIES: &[ConflictPolicy] = &[
    ConflictPolicy::Ask,
    ConflictPolicy::Skip,
    ConflictPolicy::Overwrite,
    ConflictPolicy::OverwriteOlder,
    ConflictPolicy::SkipSame,
    ConflictPolicy::AutoRename,
];

fn conflict_policy_label(policy: ConflictPolicy) -> String {
    match policy {
        // Translators: an option of "what to do when a file already exists": ask the user each time.
        ConflictPolicy::Ask => pgettext("conflict policy", "Ask"),
        // Translators: an option of "what to do when a file already exists": skip the file.
        ConflictPolicy::Skip => gettext("Skip"),
        // Translators: an option of "what to do when a file already exists": replace it.
        ConflictPolicy::Overwrite => gettext("Overwrite"),
        // Translators: an option of "what to do when a file already exists": replace it only if the source is newer.
        ConflictPolicy::OverwriteOlder => gettext("Overwrite if newer"),
        // Translators: an option of "what to do when a file already exists": replace it only if it is smaller than the source.
        ConflictPolicy::OverwriteSmaller => gettext("Overwrite if smaller"),
        // Translators: an option of "what to do when a file already exists": replace it only if it is larger than the source.
        ConflictPolicy::OverwriteLarger => gettext("Overwrite if larger"),
        // Translators: answer of the "already exists" question and choice of "When files conflict": leave out a file that has the size and the modification date of the one there; the contents are not compared, and files that differ are asked about.
        ConflictPolicy::SkipSame => gettext("Skip if same size and date"),
        // Translators: an option of "what to do when a file already exists": give the new file another name.
        ConflictPolicy::RenameNew | ConflictPolicy::AutoRename => gettext("Auto rename"),
        // Translators: an option of "what to do when a file already exists": give the file that is already there another name and write the new file under the original name.
        ConflictPolicy::RenameExisting => gettext("Rename the existing file"),
    }
}

/// The choice of what to do with files that already exist, offering `policies`
/// (see [`selected_policy`] and [`select_policy`]).
fn conflict_policy_dropdown(policies: &[ConflictPolicy]) -> gtk::DropDown {
    let labels: Vec<String> = policies
        .iter()
        .map(|policy| conflict_policy_label(*policy))
        .collect();
    gtk::DropDown::from_strings(&labels.iter().map(String::as_str).collect::<Vec<_>>())
}

/// The policy chosen in a [`conflict_policy_dropdown`] of `policies`.
fn selected_policy(dropdown: &gtk::DropDown, policies: &[ConflictPolicy]) -> ConflictPolicy {
    policies
        .get(dropdown.selected() as usize)
        .copied()
        .unwrap_or(ConflictPolicy::Ask)
}

/// Selects `policy` in a [`conflict_policy_dropdown`] of `policies`; one that
/// is not offered there (a default from Preferences that this operation does
/// not carry out) becomes "Ask".
fn select_policy(dropdown: &gtk::DropDown, policies: &[ConflictPolicy], policy: ConflictPolicy) {
    let policy = if policy == ConflictPolicy::RenameNew {
        ConflictPolicy::AutoRename
    } else {
        policy
    };
    let index = policies.iter().position(|offered| *offered == policy);
    dropdown.set_selected(
        index
            .and_then(|index| u32::try_from(index).ok())
            .unwrap_or(0),
    );
}

/// The extra content of the conflict dialog: the source and the destination
/// file as two rows of a boxed list (role as the title, path and file
/// information below it), then the rename field and "Apply to all".
fn conflict_options(
    files: &[(String, String, String)],
    rename: &gtk::Entry,
    apply: &gtk::CheckButton,
) -> gtk::Box {
    let extra = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    for (role, path, info) in files {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(role);
        row.set_subtitle(&format!("{path}\n{info}"));
        row.set_tooltip_text(Some(path));
        row.add_css_class("property");
        select_by_mouse_only(&row);
        copy_on_shortcut(&row, path);
        list.append(&row);
    }
    extra.append(&list);
    extra.append(rename);
    extra.append(apply);
    extra
}

/// Makes the subtitle of `row` selectable with the mouse without giving it a
/// Tab stop of its own: the row is the one stop, and its subtitle is what a
/// screen reader reads for it.
fn select_by_mouse_only(row: &adw::ActionRow) {
    row.set_subtitle_selectable(true);
    let mut pending = vec![row.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = pending.pop() {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            if label.is_selectable() {
                // Not `focusable`: a selectable label then still claims the
                // focus it cannot take, and Tab gets stuck on the row.
                label.set_can_focus(false);
            }
            continue;
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            pending.push(current);
        }
    }
}

/// Ctrl+C on the focused `row` copies `text` (the keyboard's way to what the
/// mouse can select in it).
fn copy_on_shortcut(row: &adw::ActionRow, text: &str) {
    let controller = gtk::ShortcutController::new();
    let text = text.to_owned();
    let action = gtk::CallbackAction::new(move |row, _| {
        row.clipboard().set_text(&text);
        glib::Propagation::Stop
    });
    controller.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("<Control>c|<Control>Insert"),
        Some(action),
    ));
    row.add_controller(controller);
}

fn mask_selection(
    entries: &[std::sync::Arc<lcmd_core::Entry>],
    input: &str,
) -> Result<Vec<std::sync::Arc<lcmd_core::Entry>>, String> {
    let mask = Mask::parse(input).map_err(|_| gettext("Invalid mask."))?;
    let selected: Vec<_> = entries
        .iter()
        .filter(|entry| entry.is_dir_like() || mask.matches(&entry.name.to_string_lossy()))
        .cloned()
        .collect();
    if selected.is_empty() {
        Err(gettext("No selected files match the mask."))
    } else {
        Ok(selected)
    }
}

/// The status line of the progress window.
/// Width of the progress window's text labels in characters; longer text is
/// ellipsized, so the window keeps its size.
const PROGRESS_LABEL_CHARS: i32 = 48;

fn current_label(progress: &JobProgress) -> String {
    // Only the name: the full path is in the label's tooltip.
    let target = progress
        .phase_target
        .as_ref()
        .map_or_else(String::new, |target| {
            let text = target.to_string();
            let name = text
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(&text);
            name.to_owned()
        });
    match (progress.phase, target.is_empty()) {
        // Translators: status of the progress window; {name} is a file name.
        (JobPhase::Finishing, false) => {
            gettext("Finishing write to {name}…").fill(&[("name", &target)])
        }
        (JobPhase::Finishing, true) => gettext("Finishing write to…"),
        // Translators: status of the progress window; {name} is a file name.
        (JobPhase::Verifying, false) => gettext("Verifying {name}…").fill(&[("name", &target)]),
        (JobPhase::Verifying, true) => gettext("Verifying…"),
        (JobPhase::Listing, _) => progress.current.as_ref().map_or_else(
            || gettext("Looking for files…"),
            // Translators: status of the progress window while a search walks the folders; {folder} is the folder being read.
            |folder| gettext("Looking for files in {folder}…").fill(&[("folder", folder)]),
        ),
        // Translators: status of the progress window while a folder is deleted; {name} is the name of the folder.
        (JobPhase::Removing, false) => gettext("Deleting {name}…").fill(&[("name", &target)]),
        (JobPhase::Removing, true) => gettext("Deleting…"),
        (JobPhase::Command, _) => progress.note.clone().unwrap_or_else(|| gettext("Working…")),
        (JobPhase::Transferring, _) => progress.current.as_ref().map_or_else(
            || gettext("Preparing…"),
            // An item of the trash by its name, not by the trash's id.
            |current| lcmd_core::trash::short_name(current).unwrap_or_else(|| current.to_string()),
        ),
    }
}

/// The details line of a job that transfers. One that moves no data (to the
/// trash, a restore, an undo of these) has no rate to show and none to guess
/// the end from, and so has one that is still preparing.
fn transfer_details(progress: &JobProgress, elapsed: &str) -> String {
    if moves_no_data(progress) || preparing(progress) {
        // Translators: {elapsed} is a time such as "1:05".
        return gettext("Elapsed {elapsed}").fill(&[("elapsed", &elapsed)]);
    }
    // Translators: {elapsed} is a time such as "1:05", {speed} a transfer rate such as "12 MB", {eta} the remaining time such as "0:30".
    gettext("Elapsed {elapsed} · {speed}/s · ETA {eta}").fill(&[
        ("elapsed", &elapsed),
        (
            "speed",
            &crate::appearance::size_format::format(progress.speed_bps),
        ),
        ("eta", &eta_text(progress.eta)),
    ])
}

/// Whether nothing has been taken up yet: the line above says "Preparing…".
fn preparing(progress: &JobProgress) -> bool {
    progress.current.is_none() && progress.bytes_done == 0 && progress.speed_bps == 0
}

/// Whether the job counts items only: no bytes of the job or of the current
/// file are planned.
fn moves_no_data(progress: &JobProgress) -> bool {
    progress.bytes_total == 0 && progress.current_bytes_total == 0 && progress.files_total > 0
}

fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The remaining time, written as the elapsed time is.
fn eta_text(eta: Option<Duration>) -> String {
    eta.map_or_else(|| "—".into(), format_elapsed)
}

/// Elapsed time, then speed and ETA. A paused job, and one whose destination is
/// being flushed or verified, has no speed and no ETA to claim.
fn details_label(job: &Job) -> String {
    let elapsed = format_elapsed(job.started.elapsed());
    if job.paused || job.state == JobState::Paused {
        // Translators: the line of a paused job; {elapsed} is a time such as "1:05".
        return gettext("Elapsed {elapsed} · Paused").fill(&[("elapsed", &elapsed)]);
    }
    if let Some(waiting) = stall::waiting_line(job, &elapsed) {
        return waiting;
    }
    match job.progress.phase {
        JobPhase::Transferring => transfer_details(&job.progress, &elapsed),
        // Translators: {elapsed} is a time such as "1:05".
        JobPhase::Command => gettext("Elapsed {elapsed}").fill(&[("elapsed", &elapsed)]),
        // Translators: {elapsed} is a time such as "1:05".
        JobPhase::Finishing => {
            gettext("Elapsed {elapsed} · waiting for the destination to commit the data")
                .fill(&[("elapsed", &elapsed)])
        }
        // Translators: {elapsed} is a time such as "1:05".
        JobPhase::Verifying => gettext("Elapsed {elapsed} · comparing source and destination")
            .fill(&[("elapsed", &elapsed)]),
        // Translators: {elapsed} is a time such as "1:05"; the count of files found so far follows.
        JobPhase::Listing => ngettext(
            "Elapsed {elapsed} · 1 file found",
            "Elapsed {elapsed} · {n} files found",
            job.progress.files_done,
        )
        .fill(&[("elapsed", &elapsed)]),
        // Nothing is known of the size of the folder: only what is gone so far.
        JobPhase::Removing if job.progress.files_done == 0 => {
            // Translators: {elapsed} is a time such as "1:05".
            gettext("Elapsed {elapsed}").fill(&[("elapsed", &elapsed)])
        }
        // Translators: {elapsed} is a time such as "1:05"; the count of files and folders deleted so far follows.
        JobPhase::Removing => ngettext(
            "Elapsed {elapsed} · 1 item deleted",
            "Elapsed {elapsed} · {n} items deleted",
            job.progress.files_done,
        )
        .fill(&[("elapsed", &elapsed)]),
    }
}

fn fraction(progress: &JobProgress) -> f64 {
    if progress.bytes_total > 0 {
        ratio(progress.bytes_done, progress.bytes_total)
    } else if progress.files_total > 0 {
        ratio(progress.files_done, progress.files_total)
    } else {
        0.0
    }
}

fn ratio(done: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let units = (u128::from(done).min(u128::from(total)) * 10_000) / u128::from(total);
    f64::from(u32::try_from(units).unwrap_or(10_000)) / 10_000.0
}

/// The folders to create for `text` (a name, or a relative `/`-separated path)
/// in the archive folder `directory`, parents first; `None` for an empty text,
/// an absolute path or one with `.` or `..`.
fn archive_folder_chain(directory: &Location, text: &str) -> Option<Vec<Location>> {
    let Location::Archive { container, inner } = directory else {
        return None;
    };
    let mut path = inner.0.clone();
    let mut chain = Vec::new();
    for part in text.split(['/', '\\']).filter(|part| !part.is_empty()) {
        if part == "." || part == ".." {
            return None;
        }
        path.push(part);
        chain.push(Location::Archive {
            container: container.clone(),
            inner: lcmd_core::location::ArchivePath(path.clone()),
        });
    }
    (!chain.is_empty() && !text.starts_with(['/', '\\'])).then_some(chain)
}

fn resolve_path(base: &Path, text: &str) -> PathBuf {
    let typed = lcmd_core::platform::winpath::typed_path(text);
    let path = Path::new(typed.as_ref());
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Counts the objects under the folders among `entries` on a worker thread and
/// adds the number to the delete confirmation `alert` (whose body is `names`).
fn count_objects_for(
    alert: &QuestionDialog,
    window: &LcmdWindow,
    entries: &[std::sync::Arc<lcmd_core::Entry>],
    names: &str,
    cancel: lcmd_core::CancelToken,
) {
    // Translators: shown while the objects under folders of cloud storage are counted.
    alert.set_body(&format!(
        "{names}\n\n{}",
        gettext("Counting the objects to delete…")
    ));
    let registry = window.registry();
    let locations: Vec<Location> = entries.iter().map(|entry| entry.location.clone()).collect();
    let alert = alert.downgrade();
    let names = names.to_owned();
    glib::spawn_future_local(async move {
        let worker = cancel.clone();
        let count = gio::spawn_blocking(move || {
            let mut objects = 0_u64;
            for location in &locations {
                let vfs = registry.resolve(location);
                let size =
                    lcmd_core::vfs::calculate_directory_size(vfs.as_ref(), location, &worker)?;
                objects += size.files;
            }
            Ok::<u64, lcmd_core::VfsError>(objects)
        })
        .await;
        let Some(alert) = alert.upgrade() else {
            return;
        };
        if cancel.is_cancelled() {
            return;
        }
        let line = match count {
            Ok(Ok(objects)) => ngettext(
                "This deletes 1 object in total, everything under the selected folders.",
                "This deletes {n} objects in total, everything under the selected folders.",
                objects,
            )
            .fill(&[("n", &objects)]),
            _ => gettext("Everything under the selected folders is deleted."),
        };
        alert.set_body(&format!("{names}\n\n{line}"));
    });
}

fn transfer_default(
    destination: &Location,
    moving: bool,
    name: &std::ffi::OsStr,
    count: usize,
) -> Location {
    if !moving || count != 1 {
        return destination.clone();
    }
    match destination {
        Location::Local(path) => Location::local(path.join(name)),
        _ if crate::plugins::places::is_place(destination) => {
            crate::plugins::places::child(destination, &name.to_string_lossy())
                .unwrap_or_else(|| destination.clone())
        }
        Location::Remote { uri } if lcmd_core::network::is_cloud_uri(uri) => {
            lcmd_core::network::CloudUri::parse(uri)
                .ok()
                .and_then(|cloud| cloud.child(&name.to_string_lossy()))
                .map_or_else(
                    || destination.clone(),
                    |child| Location::Remote {
                        uri: child.to_uri(),
                    },
                )
        }
        Location::Remote { uri } => Location::Remote {
            uri: lcmd_gio::file_for_uri(uri).child(name).uri().to_string(),
        },
        _ => destination.clone(),
    }
}

fn resolve_transfer_target(base: &Location, text: &str) -> Option<Location> {
    if let Some(place) = crate::plugins::places::parse(text) {
        return Some(place);
    }
    if crate::plugins::places::is_place(base)
        && !Path::new(text).has_root()
        && !text.contains("://")
    {
        return crate::plugins::places::relative(base, text);
    }
    if text.contains("://") {
        return (crate::network::valid_folder_uri(text) || crate::network::cloud::valid_uri(text))
            .then(|| Location::Remote {
                uri: text.to_owned(),
            });
    }
    match base {
        Location::Remote { uri }
            if crate::network::cloud::valid_uri(uri) && !Path::new(text).has_root() =>
        {
            crate::network::cloud::resolve_relative(uri, text).map(|uri| Location::Remote { uri })
        }
        Location::Remote { uri } if !Path::new(text).has_root() => {
            let uri = lcmd_gio::file_for_uri(uri)
                .resolve_relative_path(text)
                .uri()
                .to_string();
            crate::network::valid_folder_uri(&uri).then_some(Location::Remote { uri })
        }
        Location::Local(path) => Some(Location::local(resolve_path(path, text))),
        Location::Archive { .. } if !Path::new(text).has_root() => {
            let chain = archive_folder_chain(base, text)?;
            chain.last().cloned()
        }
        Location::Remote { .. } | Location::Archive { .. } if Path::new(text).has_root() => Some(
            Location::local(lcmd_core::platform::winpath::typed_path(text).as_ref()),
        ),
        _ => None,
    }
}

/// A copy or move target whose last part is a name mask (`/backup/*.bak`): the
/// folder it names and the mask. `None` when the text holds no mask; `Err`
/// carries the message for the target field when the folder cannot be resolved.
/// Whether a local folder exists is for the caller to look up.
fn resolve_mask_target(base: &Location, text: &str) -> Option<Result<(Location, String), String>> {
    let (folder_text, mask) = lcmd_core::ops::name_mask::split_target(text.trim())?;
    let folder = if folder_text.is_empty() {
        Some(base.clone())
    } else {
        resolve_transfer_target(base, folder_text)
    };
    Some(match folder {
        Some(folder) => Ok((folder, mask.to_owned())),
        None => Err(missing_folder(text)),
    })
}

/// The message for a target whose folder is not there: the folder before a
/// name mask, else the whole target.
fn missing_folder(text: &str) -> String {
    let text = text.trim();
    let folder = lcmd_core::ops::name_mask::split_target(text).map_or_else(
        || text.trim_end_matches(std::path::is_separator),
        |(folder, _)| folder,
    );
    // Translators: {folder} is the folder part of a copy or move target that does not exist.
    gettext("The folder {folder} does not exist").fill(&[("folder", &folder)])
}

fn dialog(_window: &LcmdWindow, title: &str) -> (adw::Dialog, gtk::Box) {
    crate::dialogs::dialog_defaults::form(title, None, crate::dialogs::dialog_defaults::FORM_WIDTH)
}

fn select(window: &LcmdWindow, side: Side, path: &Path) -> bool {
    let panel = window.panel(side);
    let selection = panel.selection();
    if let Some(position) = (0..selection.n_items()).find(|&index| {
        selection
            .item(index)
            .and_downcast::<crate::panel::entry_object::EntryObject>()
            .and_then(|o| o.entry())
            .is_some_and(|e| e.location == Location::local(path))
    }) {
        selection.set_selected(position);
        window.dispatch(lcmd_core::Msg::SwitchActiveTo(side));
        true
    } else {
        false
    }
}

fn contains(window: &LcmdWindow, side: Side, path: &Path) -> bool {
    let selection = window.panel(side).selection();
    (0..selection.n_items()).any(|index| {
        selection
            .item(index)
            .and_downcast::<crate::panel::entry_object::EntryObject>()
            .and_then(|object| object.entry())
            .is_some_and(|entry| entry.location == Location::local(path))
    })
}

pub(crate) fn descendants(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    fn walk(widget: &gtk::Widget, result: &mut Vec<gtk::Widget>) {
        result.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(w) = child {
            child = w.next_sibling();
            walk(&w, result);
        }
    }
    let mut result = Vec::new();
    walk(widget.as_ref(), &mut result);
    result
}

fn click(widgets: &[gtk::Widget], name: &str) -> Result<(), String> {
    let button = widgets
        .iter()
        .find_map(|w| {
            w.clone()
                .downcast::<gtk::Button>()
                .ok()
                .filter(|b| b.label().as_deref() == Some(name))
        })
        .ok_or_else(|| format!("{name} button missing"))?;
    button.emit_clicked();
    Ok(())
}

#[cfg(test)]
mod conflict_label_tests {
    use lcmd_core::{ConflictPolicy, SettingKind, SettingsSchema};

    /// Preferences names the choices as the Copy and Move dialogs do.
    #[test]
    fn preferences_name_conflict_policies_as_the_dialogs_do() {
        let choices = SettingsSchema::pages()
            .iter()
            .flat_map(|page| page.settings)
            .find(|setting| setting.key == "file_ops.conflict_policy")
            .and_then(|setting| match setting.kind {
                SettingKind::Choice(choices) => Some(choices),
                _ => None,
            })
            .expect("the conflict policy is a choice");
        for (value, label) in choices {
            assert_eq!(
                *label,
                super::conflict_policy_label(ConflictPolicy::parse(value)),
                "{value}"
            );
        }
    }
}
