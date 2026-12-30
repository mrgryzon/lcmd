#[cfg(test)]
#[path = "tests/unit_tests.rs"]
mod tests;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::plural::{plural, plural_len};
use lcmd_core::sync::CaseClash;
use lcmd_core::{CancelToken, DiffItem, DiffStatus, Location, Side, SyncAction, SyncOptions, n_};
use libadwaita as adw;

use crate::dialogs::chooser::TooltipAway;
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// Results waiting between the comparison thread and the window. The bound
/// keeps memory in check when the comparison finds entries faster than the
/// window lists them; the comparison then waits.
const QUEUE_CAPACITY: usize = 16 * 1024;
/// How long one turn of the result timer may spend taking results, so the
/// window keeps drawing and reacting to input however fast results arrive.
const TAKE_BUDGET: Duration = Duration::from_millis(8);
/// Results taken from the queue at a time within that budget.
const TAKE_BATCH: usize = 2048;
/// The most results one turn takes, whatever the budget allows.
const TURN_LIMIT: usize = 16 * 1024;

/// The list view creates the widgets of its first rows (about 200) in the
/// model change that brings them, and a row costs about half a millisecond. So
/// while fewer than `RAMP_ROWS` rows are listed (and fewer than `RAMP_ITEMS`
/// items were taken) a turn takes only a quarter more than the turns before,
/// which spreads that cost over several turns instead of one long stall.
const RAMP_ROWS: u32 = 256;
const RAMP_ITEMS: usize = 20_000;

/// Closes the result queue when the comparison thread ends, however it ends.
struct CloseOnDrop(Arc<lcmd_core::ResultQueue<DiffItem>>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

pub(crate) mod compare_view;
mod connect;
mod form;
mod keys;
mod pair;
mod results;
mod selection;

#[derive(Default, Clone)]
enum Phase {
    #[default]
    Idle,
    Running,
    Done,
    Cancelled,
    Failed(String),
}

#[derive(Default)]
struct State {
    items: Vec<DiffItem>,
    /// The options of the last finished comparison; the compare view needs them
    /// to compare a single row again after saving.
    row_options: Option<SyncOptions>,
    /// Visible selected rows.
    selected: usize,
    /// Outcome of the last "apply action" command, shown in the summary.
    note: String,
    /// The status line says why the planned actions cannot be synchronized.
    refused: bool,
    cancel: Option<CancelToken>,
    /// Where the comparison stands; decides the empty page.
    phase: Phase,
    snapshot: Option<(Location, Location, SyncOptions)>,
    revision: u64,
}

pub(crate) fn widget<T: IsA<glib::Object>>(builder: &gtk::Builder, id: &str) -> T {
    builder
        .object(id)
        .unwrap_or_else(|| panic!("missing sync widget {id}"))
}

fn root(text: &str, originals: &[Location]) -> Result<Location, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(gettext("Both folders are required."));
    }
    if let Some(original) = originals
        .iter()
        .find(|original| original.to_string() == text)
    {
        return Ok(original.clone());
    }
    if text.contains("://") {
        Ok(Location::Remote { uri: text.into() })
    } else if std::path::Path::new(lcmd_core::platform::winpath::typed_path(text).as_ref())
        .is_absolute()
    {
        Ok(Location::local(
            lcmd_core::platform::winpath::typed_path(text).as_ref(),
        ))
    } else {
        Err(gettext("Use an absolute folder path or a remote URI."))
    }
}

fn validate_roots(left: &Location, right: &Location) -> Result<(), String> {
    match (left, right) {
        (Location::Local(left), Location::Local(right)) => {
            let left = left
                .canonicalize()
                // Translators: {error} is the reason, for example "No such file or folder".
                .map_err(|e| gettext("Left folder: {error}").fill(&[("error", &e)]))?;
            let right = right
                .canonicalize()
                // Translators: {error} is the reason, for example "No such file or folder".
                .map_err(|e| gettext("Right folder: {error}").fill(&[("error", &e)]))?;
            if left.starts_with(&right) || right.starts_with(&left) {
                return Err(gettext("Folders must not be identical or nested."));
            }
        }
        (Location::Remote { uri: left }, Location::Remote { uri: right }) => {
            let left = left.trim_end_matches('/');
            let right = right.trim_end_matches('/');
            if left == right
                || left.strip_prefix(right).is_some_and(|s| s.starts_with('/'))
                || right.strip_prefix(left).is_some_and(|s| s.starts_with('/'))
            {
                return Err(gettext("Folders must not be identical or nested."));
            }
        }
        _ if left == right => return Err(gettext("Folders must not be identical.")),
        _ => {}
    }
    Ok(())
}

fn visible(status: DiffStatus, filter: u32) -> bool {
    match filter {
        1 => status != DiffStatus::Same,
        2 => status == DiffStatus::OnlyLeft,
        3 => status == DiffStatus::OnlyRight,
        4 => matches!(
            status,
            DiffStatus::Newer
                | DiffStatus::Older
                | DiffStatus::Different
                | DiffStatus::TypeMismatch
                | DiffStatus::CaseClash
        ),
        5 => status == DiffStatus::Same,
        6 => status == DiffStatus::Newer,
        7 => status == DiffStatus::Older,
        8 => status == DiffStatus::TypeMismatch,
        _ => true,
    }
}

/// Planned work: files to copy, bytes to copy, deletions and replacements.
#[derive(Clone, Copy, Default)]
struct Totals {
    files: u64,
    bytes: u64,
    /// Files and bytes copied to the right and to the left.
    to_right: (u64, u64),
    to_left: (u64, u64),
    deletes: usize,
    /// Type mismatches resolved by deleting one side and copying the other.
    replaces: usize,
    /// Items left out because their names differ only in case from others
    /// (see [`CaseClash`]).
    clashes: usize,
    /// Copies that only change the spelling of a name.
    renames: usize,
}

fn totals(items: &[DiffItem]) -> Totals {
    let mut totals = Totals::default();
    for item in items {
        if item.status == DiffStatus::CaseClash && item.action == SyncAction::Skip {
            totals.clashes += 1;
        }
        if item.is_replace() {
            totals.replaces += 1;
        }
        let entry = match item.action {
            SyncAction::CopyToRight => item.left.as_ref(),
            SyncAction::CopyToLeft => item.right.as_ref(),
            SyncAction::DeleteLeft => {
                totals.deletes += 1;
                item.left.as_ref()
            }
            SyncAction::DeleteRight => {
                totals.deletes += 1;
                item.right.as_ref()
            }
            SyncAction::Skip => None,
        };
        if item.only_renames() {
            totals.renames += 1;
            continue;
        }
        if let Some(entry) = entry.filter(|entry| !entry.is_dir()) {
            totals.files += 1;
            let size = entry.size.unwrap_or(0);
            let direction = match item.action {
                SyncAction::CopyToRight => &mut totals.to_right,
                SyncAction::CopyToLeft => &mut totals.to_left,
                _ => continue,
            };
            direction.0 += 1;
            direction.1 = direction.1.saturating_add(size);
            totals.bytes = totals.bytes.saturating_add(size);
        }
    }
    totals
}

/// The status line of a finished comparison.
fn compared_status(state: &State) -> String {
    plural_len(state.items.len(), "1 item compared", "{n} items compared")
}

fn update_summary(state: &State, summary: &gtk::Label, sync: &gtk::Button) {
    let Totals {
        to_right,
        to_left,
        deletes,
        replaces,
        clashes,
        renames,
        ..
    } = totals(&state.items);
    // Items are deleted for these; a name clash only warns.
    let deleting = deletes + replaces > 0;
    let size = |bytes| crate::appearance::size_format::format(bytes);
    // The parts of the summary line, joined with a separator.
    let mut parts = Vec::new();
    // Deletions lead when there are some, beside their icon.
    let deletions = plural_len(deletes, "1 deletion planned", "{n} deletions planned");
    if deletes > 0 {
        parts.push(deletions.clone());
    }
    if to_right.0 > 0 {
        parts.push(
            // Translators: part of the synchronization summary: what is copied
            // to the right; {files} is a count such as "3 files", {size} a size.
            gettext("→ {files}, {size}").fill(&[
                ("files", &plural(to_right.0, "1 file", "{n} files")),
                ("size", &size(to_right.1)),
            ]),
        );
    }
    if to_left.0 > 0 {
        parts.push(
            // Translators: like the previous one, for what is copied to the left.
            gettext("← {files}, {size}").fill(&[
                ("files", &plural(to_left.0, "1 file", "{n} files")),
                ("size", &size(to_left.1)),
            ]),
        );
    }
    if deletes == 0 {
        parts.push(deletions);
    }
    if replaces > 0 {
        parts.push(plural_len(
            replaces,
            "1 replacement planned",
            "{n} replacements planned",
        ));
    }
    if renames > 0 {
        parts.push(plural_len(
            renames,
            "1 rename planned",
            "{n} renames planned",
        ));
    }
    if clashes > 0 {
        parts.push(plural_len(
            clashes,
            "1 name clash left out",
            "{n} name clashes left out",
        ));
    }
    if state.selected > 0 {
        parts.push(plural_len(state.selected, "1 selected", "{n} selected"));
    }
    if !state.note.is_empty() {
        parts.push(state.note.clone());
    }
    summary.set_label(&if state.items.is_empty() {
        gettext("No actions")
    } else {
        parts.join(" · ")
    });
    // Deletions, replacements and clashes are marked beside the line too.
    if let Some(icon) = summary.prev_sibling().and_downcast::<gtk::Image>() {
        icon.set_visible(deletes + replaces + clashes > 0);
        let (name, class, other) = if deleting {
            ("user-trash-symbolic", "error", "warning")
        } else {
            ("dialog-warning-symbolic", "warning", "error")
        };
        icon.set_icon_name(Some(name));
        icon.remove_css_class(other);
        icon.add_css_class(class);
    }
    sync.set_sensitive(
        state.snapshot.is_some()
            && state
                .items
                .iter()
                .any(|item| item.action != SyncAction::Skip),
    );
}

/// Tooltip of the copy buttons: a copy, or on a type mismatch a replace.
fn copy_tooltip(item: &DiffItem, to_right: bool) -> String {
    match (item.status == DiffStatus::TypeMismatch, to_right) {
        (false, true) => gettext("Copy left to right"),
        (false, false) => gettext("Copy right to left"),
        (true, true) => {
            gettext("Replace right with left: delete the right item and copy the left one")
        }
        (true, false) => {
            gettext("Replace left with right: delete the left item and copy the right one")
        }
    }
}

fn status_text(status: DiffStatus) -> String {
    match status {
        DiffStatus::OnlyLeft => gettext("Only left"),
        DiffStatus::OnlyRight => gettext("Only right"),
        DiffStatus::Newer => gettext("Left newer"),
        DiffStatus::Older => gettext("Right newer"),
        DiffStatus::Same => gettext("Same"),
        DiffStatus::Different => gettext("Different"),
        DiffStatus::TypeMismatch => gettext("Type mismatch"),
        // Translators: a file or folder of a folder comparison that could not
        // be opened.
        DiffStatus::Unreadable => gettext("Not readable"),
        // Translators: a file or folder of a folder comparison whose name
        // differs only in case from others, where a side does not tell such
        // names apart.
        DiffStatus::CaseClash => gettext("Name clash"),
    }
}

/// Replaces row `index` with a freshly compared item and updates the row, its
/// visibility under the "Show" filter, the summary, the counts of "Show" and
/// the page for an empty list.
fn refresh_row(ui: &selection::Ui, index: usize, item: &DiffItem) {
    {
        let mut state = ui.state.borrow_mut();
        let Some(slot) = state.items.get_mut(index) else {
            return;
        };
        slot.clone_from(item);
        ui.results.refresh_row(&state, index);
    }
    ui.drop_hidden_from_selection();
    update_summary(&ui.state.borrow(), &ui.summary, &ui.sync);
    if let Some(update) = &*ui.row_compared.borrow() {
        update();
    }
}

/// A link row: shown as a link, or a link resolved because links are followed.
fn row_is_link(via_link: bool) -> impl Fn(&lcmd_core::Entry) -> bool {
    move |entry| via_link || entry.is_link()
}

/// The size column text for one side. Links that are compared as links show
/// their target text instead of a size.
fn side_text(entry: Option<&lcmd_core::Entry>, via_link: bool) -> String {
    let Some(entry) = entry else {
        return "—".into();
    };
    if let lcmd_core::EntryKind::Symlink { target, broken, .. } = &entry.kind {
        let target = target.to_string_lossy();
        return if *broken {
            // Translators: a symbolic link whose target does not exist; {target} is its target path.
            gettext("→ {target} (broken)").fill(&[("target", &target)])
        } else {
            gettext("→ {target}").fill(&[("target", &target)])
        };
    }
    // The size of a folder's directory entry is not the size of the folder.
    let base = entry
        .size
        .filter(|_| !entry.is_dir())
        .map_or_else(|| gettext("dir"), crate::appearance::size_format::format);
    if via_link {
        // Translators: a size followed by a note that the item was reached through a symbolic link; {size} is a size such as "1.5 MiB".
        gettext("{size} (link)").fill(&[("size", &base)])
    } else {
        base
    }
}

fn mismatch_tooltip(label: &gtk::Label, item: &DiffItem) {
    if let Some(reason) = clash_reason(item) {
        label.set_tooltip_text(Some(&reason));
    } else if item.status == DiffStatus::TypeMismatch {
        // Translators: {left} and {right} describe the kind of the item on each side,
        // for example "file" or "folder".
        label.set_tooltip_text(Some(&gettext("Left: {left}. Right: {right}.").fill(&[
            ("left", &kind_text(item.left.as_ref())),
            ("right", &kind_text(item.right.as_ref())),
        ])));
    }
}

fn kind_text(entry: Option<&lcmd_core::Entry>) -> String {
    match entry.map(|entry| &entry.kind) {
        None => gettext("missing"),
        Some(lcmd_core::EntryKind::File) => gettext("file"),
        Some(lcmd_core::EntryKind::Dir) => gettext("folder"),
        Some(lcmd_core::EntryKind::Special) => gettext("special file"),
        Some(lcmd_core::EntryKind::Symlink { target, .. }) => {
            // Translators: {target} is the path the symbolic link points to.
            gettext("link to {target}").fill(&[("target", &target.to_string_lossy())])
        }
    }
}

/// The note shown after rows below a replaced folder were set to skip.
fn skipped_note(count: usize) -> String {
    if count == 0 {
        return String::new();
    }
    plural_len(
        count,
        "1 row below the replaced folder set to skip",
        "{n} rows below the replaced folder set to skip",
    )
}

/// Why a row with a name clash is not simply copied.
fn clash_reason(item: &DiffItem) -> Option<String> {
    let CaseClash { other, copy, .. } = item.clash.as_ref()?;
    let on_left = item.left.is_some();
    let text = match (copy, on_left) {
        (true, true) => {
            // Translators: {name} and {other} are paths of files or folders on the left side.
            gettext(
                "{name} and {other} differ only in case, which the right folder does not tell apart: copy at most one of them",
            )
        }
        (true, false) => {
            // Translators: {name} and {other} are paths of files or folders on the right side.
            gettext(
                "{name} and {other} differ only in case, which the left folder does not tell apart: copy at most one of them",
            )
        }
        (false, true) => {
            // Translators: {name} is a path on the left side, {other} the path
            // on the right side that has the name in another case.
            gettext(
                "{name} is not copied: it differs only in case from {other} on the right, and is not paired with it",
            )
        }
        (false, false) => {
            // Translators: {name} is a path on the right side, {other} the path
            // on the left side that has the name in another case.
            gettext(
                "{name} is not copied: it differs only in case from {other} on the left, and is not paired with it",
            )
        }
    };
    Some(text.fill(&[
        ("name", &item.shown_path().display()),
        ("other", &other.display()),
    ]))
}

/// The path of a row as the list shows it: both spellings of a pair that the
/// sides spell differently.
fn display_path(item: &DiffItem) -> String {
    match item.spellings() {
        Some((left, right)) => format!("{} \u{2194} {}", left.display(), right.display()),
        None => item.shown_path().display().to_string(),
    }
}

/// The path of a row as a screen reader reads it.
fn spoken_path(item: &DiffItem) -> String {
    match item.spellings() {
        // Translators: the two spellings of a file or folder of a folder
        // comparison; {left} and {right} are paths.
        Some((left, right)) => gettext("{left} on the left, {right} on the right")
            .fill(&[("left", &left.display()), ("right", &right.display())]),
        None => item.shown_path().display().to_string(),
    }
}

/// The label of the planned action of `item`; a replace (a type mismatch
/// copied over the other side) reads differently from a copy.
fn planned_text(item: &DiffItem) -> String {
    if item.only_renames() {
        return if item.action == SyncAction::CopyToRight {
            // Translators: action of a folder comparison row: only the spelling
            // of the name on the right changes.
            gettext("Rename →")
        } else {
            // Translators: like the previous one, on the left.
            gettext("← Rename")
        };
    }
    match (item.action, item.is_replace()) {
        (SyncAction::CopyToRight, true) => gettext("Replace with left"),
        (SyncAction::CopyToLeft, true) => gettext("Replace with right"),
        (action, _) => action_label(action),
    }
}

/// What the planned copy does, where it changes the spelling of the name.
fn spelling_text(item: &DiffItem, to_right: bool) -> Option<String> {
    let name = item.new_name()?.to_string_lossy();
    let text = match (item.only_renames(), item.is_replace(), to_right) {
        (true, _, true) => {
            // Translators: {name} is a file or folder name.
            gettext("Rename the right one to {name}")
        }
        (true, _, false) => {
            // Translators: {name} is a file or folder name.
            gettext("Rename the left one to {name}")
        }
        // A folder that stays is only renamed: what is in it has rows of its own.
        (false, false, true) if item.left.as_ref().is_some_and(lcmd_core::Entry::is_dir) => {
            // Translators: {name} is a folder name.
            gettext("Rename the right one to {name}")
        }
        (false, false, false) if item.left.as_ref().is_some_and(lcmd_core::Entry::is_dir) => {
            // Translators: {name} is a folder name.
            gettext("Rename the left one to {name}")
        }
        (false, false, true) => {
            // Translators: {name} is a file name.
            gettext("Copy left to right and rename the right one to {name}")
        }
        (false, false, false) => {
            // Translators: {name} is a file name.
            gettext("Copy right to left and rename the left one to {name}")
        }
        (false, true, true) => {
            // Translators: {name} is a file or folder name.
            gettext(
                "Replace right with left: delete the right item and copy the left one as {name}",
            )
        }
        (false, true, false) => {
            // Translators: {name} is a file or folder name.
            gettext(
                "Replace left with right: delete the left item and copy the right one as {name}",
            )
        }
    };
    Some(text.fill(&[("name", &name)]))
}

/// What a screen reader says for the planned action.
fn action_description(item: &DiffItem) -> String {
    match item.action {
        SyncAction::CopyToRight | SyncAction::CopyToLeft => {
            let to_right = item.action == SyncAction::CopyToRight;
            spelling_text(item, to_right).unwrap_or_else(|| copy_tooltip(item, to_right))
        }
        SyncAction::Skip => clash_reason(item).unwrap_or_else(|| action_label(item.action)),
        action => action_label(action),
    }
}

/// Shows the planned action of `item` in its cell: text, icon and colour.
fn set_action(button: &gtk::Button, item: &DiffItem) {
    let Some(content) = button.child() else {
        return;
    };
    let (Some(image), Some(label)) = (
        content.first_child().and_downcast::<gtk::Image>(),
        content.last_child().and_downcast::<gtk::Label>(),
    ) else {
        return;
    };
    let left_out = item.clash.is_some() && item.action == SyncAction::Skip;
    let (class, icon) = match (item.is_replace() || left_out, item.action) {
        (true, _) => ("warning", Some("dialog-warning-symbolic")),
        (_, SyncAction::CopyToRight | SyncAction::CopyToLeft) => ("accent", None),
        (_, SyncAction::DeleteLeft | SyncAction::DeleteRight) => {
            ("error", Some("user-trash-symbolic"))
        }
        (_, SyncAction::Skip) => ("dim-label", None),
    };
    for other in ["warning", "accent", "error", "dim-label"] {
        content.remove_css_class(other);
    }
    content.add_css_class(class);
    image.set_visible(icon.is_some());
    image.set_icon_name(icon);
    label.set_label(&planned_text(item));
    let tooltip = if item.is_replace() && item.new_name().is_none() {
        if item.action == SyncAction::CopyToRight {
            gettext(
                "Deletes the right item (a folder with its contents) and copies the left one in its place",
            )
        } else {
            gettext(
                "Deletes the left item (a folder with its contents) and copies the right one in its place",
            )
        }
    } else {
        action_description(item)
    };
    button.set_tooltip_text(Some(&tooltip));
    button.update_property(&[gtk::accessible::Property::Label(&action_description(item))]);
}

fn action_label(action: SyncAction) -> String {
    match action {
        SyncAction::CopyToRight => gettext("Copy →"),
        SyncAction::CopyToLeft => gettext("← Copy"),
        SyncAction::DeleteLeft => gettext("Delete left"),
        SyncAction::DeleteRight => gettext("Delete right"),
        SyncAction::Skip => gettext("Skip"),
    }
}

/// Submits a planned synchronization, asking first when it deletes or
/// replaces.
#[allow(clippy::too_many_lines)]
fn submit_sync(
    parent: &LcmdWindow,
    host: &gtk::Widget,
    close_host: &Rc<dyn Fn()>,
    operations: Vec<lcmd_core::SyncStep>,
    roots: (Location, Location),
    Totals {
        files,
        bytes,
        deletes,
        replaces,
        ..
    }: Totals,
) {
    if deletes == 0 && replaces == 0 {
        parent
            .operations()
            .synchronize(operations, roots, files, bytes);
        close_host();
        return;
    }
    let (heading, body) = if replaces == 0 {
        (
            gettext("Permanently delete selected items?"),
            // Translators: {count} is a whole sentence such as "3 deletions are selected."
            gettext("{count} Folders and their contents may be removed. This cannot be undone.")
                .fill(&[(
                    "count",
                    &plural_len(
                        deletes,
                        "1 deletion is selected.",
                        "{n} deletions are selected.",
                    ),
                )]),
        )
    } else {
        let replaced = plural_len(
            replaces,
            "1 item will be replaced: it is deleted and the item from the other side is copied in its place.",
            "{n} items will be replaced: each is deleted and the item from the other side is copied in its place.",
        );
        let body = if deletes == 0 {
            // Translators: {replaced} is a whole sentence such as "2 items will be replaced: …".
            gettext("{replaced} Folders are deleted with their contents. This cannot be undone.")
                .fill(&[("replaced", &replaced)])
        } else {
            // Translators: {replaced} and {deleted} are whole sentences such as
            // "2 items will be replaced: …" and "3 deletions are selected.".
            gettext(
                "{replaced} {deleted} Folders are deleted with their contents. This cannot be undone.",
            )
            .fill(&[
                ("replaced", &replaced),
                (
                    "deleted",
                    &plural_len(
                        deletes,
                        "1 deletion is selected.",
                        "{n} deletions are selected.",
                    ),
                ),
            ])
        };
        (gettext("Replace and delete items?"), body)
    };
    let alert = crate::dialogs::question_dialog::QuestionDialog::new(Some(&heading), Some(&body));
    alert.add_response("cancel", &gettext("Cancel"));
    alert.add_response(
        "delete",
        &if deletes > 0 {
            gettext("Synchronize and delete")
        } else {
            gettext("Synchronize and replace")
        },
    );
    alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    let pending = RefCell::new(Some((operations, roots)));
    let parent = parent.downgrade();
    let close_host = close_host.clone();
    alert.connect_response(None, move |_, response| {
        if response == "delete"
            && let (Some(parent), Some((operations, roots))) =
                (parent.upgrade(), pending.borrow_mut().take())
        {
            parent
                .operations()
                .synchronize(operations, roots, files, bytes);
            close_host();
        }
    });
    alert.present(Some(host));
}

/// Id of the in-window page.
const PAGE_ID: &str = "sync";

/// The widget that lists the comparison results (scenario and tests).
pub(crate) fn results_widget(builder: &gtk::Builder) -> gtk::Widget {
    widget::<gtk::Widget>(builder, "rows")
}

/// Number of results listed under the current filters.
pub(crate) fn result_count(builder: &gtk::Builder) -> u32 {
    widget::<gtk::ColumnView>(builder, "rows")
        .model()
        .map_or(0, |model| model.n_items())
}

pub(crate) fn inline_wanted(parent: &LcmdWindow) -> bool {
    crate::window::inline_host::inline_wanted(parent.config_snapshot().tool_windows.sync)
}

pub use pair::open_pair;

pub fn open(parent: &LcmdWindow) {
    // One synchronization at a time inside the window; a second request
    // just takes the focus.
    if inline_wanted(parent) && crate::window::inline_host::is_active(parent, PAGE_ID) {
        crate::window::inline_host::focus_page(parent, PAGE_ID);
        return;
    }
    let _ = create(parent, inline_wanted(parent));
}

/// The entries of the "Show" list, in the order of [`visible`].
fn filter_labels() -> [String; 9] {
    [
        gettext("All"),
        gettext("Only different"),
        gettext("Only left"),
        gettext("Only right"),
        gettext("Changed"),
        gettext("Same"),
        gettext("Left newer"),
        gettext("Right newer"),
        gettext("Type mismatch"),
    ]
}

/// The "Show" drop-down, the list and what is around it.
///
/// It holds the builder and so every widget of the page: a handler of one of them
/// holds it weakly, and only what closes the page holds it.
struct View {
    builder: gtk::Builder,
    state: Rc<RefCell<State>>,
    results: results::Results,
    /// Set while the drop-down's entries are replaced.
    quiet: Cell<bool>,
}

impl View {
    fn w<T: IsA<glib::Object>>(&self, id: &str) -> T {
        widget(&self.builder, id)
    }

    /// The "Show" entries with the number of results each lists.
    fn refresh_counts(&self) {
        let filter: gtk::DropDown = self.w("filter");
        let state = self.state.borrow();
        let counted = !state.items.is_empty();
        let labels: Vec<String> = (0u32..)
            .zip(filter_labels())
            .map(|(mode, label)| {
                if counted {
                    let count = state
                        .items
                        .iter()
                        .filter(|item| visible(item.status, mode))
                        .count();
                    // Translators: an entry of the "Show" list; {name} is for
                    // example "Only left", {count} the number of results.
                    gettext("{name} ({count})").fill(&[("name", &label), ("count", &count)])
                } else {
                    label
                }
            })
            .collect();
        drop(state);
        let Some(model) = filter.model().and_downcast::<gtk::StringList>() else {
            return;
        };
        let selected = filter.selected();
        let texts: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.quiet.set(true);
        model.splice(0, model.n_items(), &texts);
        filter.set_selected(selected);
        self.quiet.set(false);
    }

    /// Shows the results, or the page saying why there are none.
    fn refresh(&self) {
        let state = self.state.borrow();
        let has_items = !state.items.is_empty();
        self.w::<gtk::Widget>("results_bar").set_visible(has_items);
        let stack: gtk::Stack = self.w("results_stack");
        if self.results.shown_count() > 0 {
            stack.set_visible_child_name("results");
            return;
        }
        let mode = self.w::<gtk::DropDown>("filter").selected();
        let same = has_items
            && state
                .items
                .iter()
                .all(|item| item.status == DiffStatus::Same);
        let (icon, title, description) = match &state.phase {
            Phase::Failed(error) => (
                "dialog-error-symbolic",
                gettext("Comparison failed"),
                error.clone(),
            ),
            Phase::Running if !has_items => (
                "folder-symbolic",
                gettext("Comparing…"),
                gettext("No results yet."),
            ),
            Phase::Idle => (
                "folder-symbolic",
                gettext("Compare two folders"),
                gettext("Choose the folders and press Compare."),
            ),
            Phase::Cancelled if !has_items => (
                "process-stop-symbolic",
                gettext("Comparison stopped"),
                gettext("It was stopped before it found anything."),
            ),
            Phase::Done if !has_items => (
                "emblem-ok-symbolic",
                gettext("The folders are the same"),
                gettext("Nothing to compare was found in either of them."),
            ),
            Phase::Done if same && mode != 0 && mode != 5 => (
                "emblem-ok-symbolic",
                gettext("The folders are the same"),
                gettext("Choose “All” under “Show” to list what they hold."),
            ),
            _ => (
                "edit-find-symbolic",
                gettext("Nothing matches the filter"),
                gettext("Change “Show” or the name filter."),
            ),
        };
        let page: adw::StatusPage = self.w("empty");
        page.set_icon_name(Some(icon));
        page.set_title(&title);
        page.set_description(Some(&glib::markup_escape_text(&description)));
        stack.set_visible_child_name("empty");
    }

    fn status(&self, text: &str, error: bool) {
        let status: gtk::Label = self.w("status");
        status.set_label(text);
        if error {
            status.add_css_class("error");
        } else {
            status.remove_css_class("error");
        }
    }

    fn set_running(&self, running: bool) {
        let compare: gtk::Button = self.w("compare");
        let stop: gtk::Button = self.w("stop");
        let stack: gtk::Stack = self.w("start_stack");
        let focus = compare.has_focus() || stop.has_focus();
        compare.set_sensitive(!running);
        stop.set_sensitive(running);
        stack.set_visible_child_name(if running { "stop" } else { "compare" });
        self.w::<gtk::Revealer>("progress_revealer")
            .set_reveal_child(running);
        // While the stack showed Stop, Compare was unmapped, and GTK forgot it
        // as the default: Enter in a path field must compare again.
        if !running
            && compare.is_mapped()
            && let Some(window) = compare.root().and_downcast::<gtk::Window>()
        {
            window.set_default_widget(Some(&compare));
        }
        // A button that goes away must not take the focus with it.
        if focus {
            if running {
                stop.grab_focus();
            } else if self.results.shown_count() > 0 {
                self.results.focus();
            } else {
                self.w::<gtk::Widget>("left").grab_focus();
            }
        }
    }

    fn cancel(&self) -> bool {
        match self.state.try_borrow() {
            Ok(state) => state.cancel.as_ref().is_some_and(|cancel| {
                cancel.cancel();
                true
            }),
            Err(_) => false,
        }
    }
}

/// The narrower the window, the fewer columns: the folders go one above the
/// other, then the dates and the sizes are dropped (the tooltips keep them).
fn install_breakpoints(view: &Rc<View>) {
    let bin: adw::BreakpointBin = view.w("breakpoints");
    let apply = {
        let view = Rc::downgrade(view);
        Rc::new(move |stacked: bool, sizes: bool, dates: bool| {
            let Some(view) = view.upgrade() else {
                return;
            };
            view.w::<gtk::Box>("folders").set_orientation(if stacked {
                gtk::Orientation::Vertical
            } else {
                gtk::Orientation::Horizontal
            });
            view.w::<gtk::Button>("swap").set_icon_name(if stacked {
                "object-flip-vertical-symbolic"
            } else {
                "object-flip-horizontal-symbolic"
            });
            view.results.set_columns_shown(sizes, dates);
        })
    };
    // When several match, the one added last wins: widest first.
    for (width, stacked, sizes, dates) in [
        (960.0, false, true, false),
        (720.0, true, true, false),
        (560.0, true, false, false),
    ] {
        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            width,
            adw::LengthUnit::Sp,
        ));
        {
            let apply = apply.clone();
            breakpoint.connect_apply(move |_| apply(stacked, sizes, dates));
        }
        let apply = apply.clone();
        breakpoint.connect_unapply(move |_| apply(false, true, true));
        bin.add_breakpoint(breakpoint);
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn create(parent: &LcmdWindow, inline: bool) -> gtk::Builder {
    let builder = gtk::Builder::from_resource("/io/github/mrgryzon/lcmd/ui/generated/sync.ui");
    let window: gtk::Window = widget(&builder, "sync_window");
    crate::dialogs::popover_keys::space_activates_rows(&widget(&builder, "options_popover"));
    // The widget that holds the content: the window, or the page content
    // inside the main window.
    let host: gtk::Widget = if inline {
        let Some(content) = crate::window::inline_host::take_content(&window) else {
            return builder;
        };
        content
    } else {
        window.set_transient_for(Some(parent));
        window.clone().upcast()
    };
    let close_host: Rc<dyn Fn()> = if inline {
        let parent = parent.downgrade();
        Rc::new(move || {
            if let Some(parent) = parent.upgrade() {
                crate::window::inline_host::request_close(&parent, PAGE_ID);
            }
        })
    } else {
        let window = window.downgrade();
        Rc::new(move || {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        })
    };
    let left: gtk::Entry = widget(&builder, "left");
    let right: gtk::Entry = widget(&builder, "right");
    let originals = [parent.location(Side::Left), parent.location(Side::Right)];
    left.set_text(&originals[0].to_string());
    right.set_text(&originals[1].to_string());
    let filter: gtk::DropDown = widget(&builder, "filter");
    let labels = filter_labels();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    filter.set_model(Some(&gtk::StringList::new(&labels)));
    filter.set_selected(1);
    let follow_links: adw::SwitchRow = widget(&builder, "follow_links");
    follow_links.set_active(parent.config_snapshot().file_ops.sync_follow_links);
    let compare: gtk::Button = widget(&builder, "compare");
    let sync: gtk::Button = widget(&builder, "synchronize");
    let summary: gtk::Label = widget(&builder, "summary");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    crate::a11y::name_list(&rows, &gettext("Comparison results"));
    crate::a11y::label(&filter, &gettext("Show"));
    widget::<gtk::MenuButton>(&builder, "more_actions")
        .set_menu_model(Some(&selection::more_menu()));
    let state = Rc::new(RefCell::new(State::default()));
    let results = results::Results::new(&rows, &state);
    results.set_mode(filter.selected());
    let ui = selection::install(
        &host,
        &state,
        &results,
        &summary,
        &sync,
        &widget(&builder, "status"),
    );
    let compare_view = compare_view::install(
        &host,
        &widget(&builder, "stack"),
        &ui,
        &widget(&builder, "status"),
        parent.registry(),
    );
    let view = Rc::new(View {
        builder: builder.clone(),
        state: state.clone(),
        results: results.clone(),
        quiet: Cell::default(),
    });
    install_breakpoints(&view);
    {
        let view = Rc::downgrade(&view);
        *ui.row_compared.borrow_mut() = Some(Box::new(move || {
            if let Some(view) = view.upgrade() {
                view.refresh_counts();
                view.refresh();
            }
        }));
    }
    keys::install(
        &widget::<gtk::Stack>(&builder, "stack").upcast(),
        &builder,
        &ui,
        parent,
    );

    for (id, entry, title) in [
        (
            "browse_left",
            left.clone(),
            gettext("Choose the left folder"),
        ),
        (
            "browse_right",
            right.clone(),
            gettext("Choose the right folder"),
        ),
    ] {
        let host = host.downgrade();
        widget::<gtk::Button>(&builder, id).connect_clicked(move |button| {
            let Some(window) = host
                .upgrade()
                .and_then(|host| host.root())
                .and_downcast::<gtk::Window>()
            else {
                return;
            };
            let chooser = gtk::FileDialog::new();
            chooser.set_title(&title);
            let current = entry.text();
            if !current.is_empty() && !current.contains("://") {
                chooser.set_initial_folder(Some(&gio::File::for_path(current.trim())));
            }
            let entry = entry.clone();
            let quiet = TooltipAway::of(button);
            chooser.select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
                drop(quiet);
                if let Ok(file) = result {
                    if let Some(path) = file.path() {
                        entry.set_text(&path.to_string_lossy());
                    } else {
                        entry.set_text(file.uri().as_str());
                    }
                }
            });
        });
    }
    {
        let left = left.clone();
        let right = right.clone();
        widget::<gtk::Button>(&builder, "swap").connect_clicked(move |_| {
            let (first, second) = (left.text(), right.text());
            left.set_text(&second);
            right.set_text(&first);
        });
    }

    let invalidate: Rc<dyn Fn()> = {
        let state = state.clone();
        let sync = sync.clone();
        let view = Rc::downgrade(&view);
        Rc::new(move || {
            let outdated = {
                let mut state = state.borrow_mut();
                state.revision = state.revision.wrapping_add(1);
                state.snapshot = None;
                state.cancel.is_none() && !state.items.is_empty()
            };
            sync.set_sensitive(false);
            if outdated && let Some(view) = view.upgrade() {
                view.status(&gettext("Options changed. Compare again."), false);
            }
        })
    };
    for entry in [&left, &right] {
        let invalidate = invalidate.clone();
        entry.connect_changed(move |_| invalidate());
    }
    {
        let builder = builder.downgrade();
        let invalidate = invalidate.clone();
        let changed: Rc<dyn Fn()> = Rc::new(move || {
            invalidate();
            if let Some(builder) = builder.upgrade() {
                form::show_error(&builder, None);
                form::refresh_chips(&builder);
            }
        });
        form::on_any_change(&view.builder, &changed);
    }
    form::refresh_chips(&builder);
    {
        let parent = parent.downgrade();
        follow_links.connect_active_notify(move |row| {
            if let Some(parent) = parent.upgrade() {
                // Without a config store (tests) the choice only lives in the dialog.
                let _ = parent.save_config_setting("file_ops.sync_follow_links", &row.is_active());
            }
        });
    }
    {
        let (ui, view) = (ui.downgrade(), Rc::downgrade(&view));
        filter.connect_selected_notify(move |filter| {
            let (Some(ui), Some(view)) = (selection::Ui::upgrade(&ui), view.upgrade()) else {
                return;
            };
            if view.quiet.get() {
                return;
            }
            ui.results.set_mode(filter.selected());
            // Rows that stay visible keep their selection; hidden ones lose it.
            ui.drop_hidden_from_selection();
            view.refresh();
        });
    }
    let name_filter: gtk::SearchEntry = widget(&builder, "name_filter");
    name_filter.set_key_capture_widget(Some(&rows));
    {
        let (ui, view) = (ui.downgrade(), Rc::downgrade(&view));
        name_filter.connect_search_changed(move |entry| {
            let (Some(ui), Some(view)) = (selection::Ui::upgrade(&ui), view.upgrade()) else {
                return;
            };
            ui.results.set_name_filter(&entry.text());
            ui.drop_hidden_from_selection();
            view.refresh();
        });
    }
    // The list is sorted a little at a time: the page follows it.
    {
        let view = Rc::downgrade(&view);
        results.selection.connect_items_changed(move |_, _, _, _| {
            if let Some(view) = view.upgrade()
                && view.state.try_borrow().is_ok()
            {
                view.refresh();
            }
        });
    }
    // Esc: stop a running comparison; else clear the name filter; else leave.
    let escape: Rc<dyn Fn()> = {
        let view = Rc::downgrade(&view);
        let name_filter = name_filter.downgrade();
        let close_host = close_host.clone();
        Rc::new(move || {
            let (Some(view), Some(name_filter)) = (view.upgrade(), name_filter.upgrade()) else {
                return;
            };
            if view.cancel() {
                return;
            }
            if name_filter.text().is_empty() {
                close_host();
            } else {
                name_filter.set_text("");
                view.results.set_name_filter("");
                view.refresh();
                view.results.focus();
            }
        })
    };
    {
        let escape = escape.clone();
        name_filter.connect_stop_search(move |_| escape());
    }
    {
        let view = Rc::downgrade(&view);
        widget::<gtk::Button>(&builder, "stop").connect_clicked(move |_| {
            if let Some(view) = view.upgrade() {
                view.cancel();
            }
        });
    }
    // Down in a field of the top bar or the name filter moves into the list.
    for id in ["left", "right", "name_filter"] {
        let keys = gtk::EventControllerKey::new();
        let results = results.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            // Caps Lock and Num Lock are not modifiers here.
            if (modifiers & gtk::accelerator_get_default_mod_mask()).is_empty()
                && matches!(key, gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down)
                && results.shown_count() > 0
            {
                results.focus();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        widget::<gtk::Widget>(&builder, id).add_controller(keys);
    }
    // Unsaved edits in the compare view ask before the tool closes.
    let confirm_close: crate::window::inline_host::ConfirmClose = {
        let compare_view = compare_view.clone();
        Rc::new(move |proceed| {
            if compare_view.close_needs_answer() {
                compare_view.close_request(proceed);
            } else {
                proceed();
            }
        })
    };
    let cancel_compare: Rc<dyn Fn()> = {
        let view = view.clone();
        Rc::new(move || {
            view.cancel();
        })
    };
    if !inline {
        // The window holds what holds its widgets, and lets go when it closes.
        let open = RefCell::new(Some((compare_view, cancel_compare.clone())));
        window.connect_close_request(move |window| {
            let Some((compare_view, cancel_compare)) = open.borrow().clone() else {
                return glib::Propagation::Proceed;
            };
            cancel_compare();
            // Unsaved edits in the compare view ask first.
            let window = window.downgrade();
            if compare_view.close_request(move || {
                if let Some(window) = window.upgrade() {
                    window.close();
                }
            }) {
                glib::Propagation::Stop
            } else {
                open.take();
                glib::Propagation::Proceed
            }
        });
    }
    {
        let view = Rc::downgrade(&view);
        let summary = summary.clone();
        let sync = sync.clone();
        let ui = ui.downgrade();
        let parent = parent.downgrade();
        let window = host.downgrade();
        let left = left.clone();
        let right = right.clone();
        // The folders typed, and as they are read once their servers are
        // connected.
        let connected: Rc<RefCell<Option<[[Location; 2]; 2]>>> = Rc::default();
        compare.connect_clicked(move |button| {
            let (Some(ui), Some(view)) = (selection::Ui::upgrade(&ui), view.upgrade()) else {
                return;
            };
            let builder = view.builder.clone();
            let state = view.state.clone();
            let parsed = (|| {
                let left = root(left.text().as_str(), &originals).map_err(|e| (None, e))?;
                let right = root(right.text().as_str(), &originals).map_err(|e| (None, e))?;
                let options =
                    form::read(&builder).map_err(|(field, error)| (Some(field), error))?;
                Ok::<_, (Option<&str>, String)>((left, right, options))
            })();
            let (left, right, options) = match parsed {
                Ok(value) => value,
                Err((field, error)) => {
                    form::show_error(&builder, field);
                    view.status(&error, true);
                    return;
                }
            };
            let Some(parent) = parent.upgrade() else {
                return;
            };
            let typed = [left, right];
            let [left, right] = match connected.take() {
                Some([asked, read]) if asked == typed => read,
                _ if typed.iter().any(connect::is_server) => {
                    connect::connect(&parent, &window, button, &view, &connected, typed);
                    return;
                }
                _ => typed,
            };
            let registry = parent.registry();
            widget::<gtk::MenuButton>(&builder, "options_button").popdown();
            widget::<gtk::SearchEntry>(&builder, "name_filter").set_text("");
            ui.results.set_name_filter("");
            ui.results.clear();
            let cancel = CancelToken::default();
            let revision = state.borrow().revision;
            *state.borrow_mut() = State {
                cancel: Some(cancel.clone()),
                phase: Phase::Running,
                revision,
                ..State::default()
            };
            sync.set_sensitive(false);
            view.refresh_counts();
            view.refresh();
            view.set_running(true);
            let progress: gtk::Label = view.w("progress_label");
            progress.set_label(&gettext("Comparing…"));
            view.status(&gettext("Comparing…"), false);
            summary.set_label(&gettext("No actions"));
            if let Some(icon) = summary.prev_sibling() {
                icon.set_visible(false);
            }
            let queue = Arc::new(lcmd_core::ResultQueue::new(QUEUE_CAPACITY));
            let (done_sender, done_receiver) = mpsc::channel();
            let worker_left = left.clone();
            let worker_right = right.clone();
            let worker_options = options.clone();
            {
                let queue = queue.clone();
                std::thread::spawn(move || {
                    // Closed last, also when the comparison panics, so the
                    // window always learns that the results ended.
                    let _close = CloseOnDrop(queue.clone());
                    let result = validate_roots(&worker_left, &worker_right).and_then(|()| {
                        lcmd_core::compare_stream(
                            &registry,
                            &worker_left,
                            &worker_right,
                            &worker_options,
                            &cancel,
                            |item| {
                                // A closed queue means the window went away.
                                if !queue.push(item, &cancel) {
                                    cancel.cancel();
                                }
                            },
                        )
                        .map_err(|error| error.to_string())
                    });
                    let _ = done_sender.send(result);
                });
            }
            let summary = summary.clone();
            let sync = sync.clone();
            let window = window.clone();
            let results = ui.results.clone();
            let mut listed = 0usize;
            glib::timeout_add_local(Duration::from_millis(40), move || {
                let state = view.state.clone();
                if window.upgrade().is_none() {
                    queue.close();
                    if let Some(cancel) = &state.borrow().cancel {
                        cancel.cancel();
                    }
                    return glib::ControlFlow::Break;
                }
                // Everything taken in this turn is listed with one model change.
                let turn = Instant::now();
                let mut items = Vec::new();
                let cancelled = state
                    .borrow()
                    .cancel
                    .as_ref()
                    .is_some_and(CancelToken::is_cancelled);
                loop {
                    let limit =
                        if !cancelled && results.shown_count() < RAMP_ROWS && listed < RAMP_ITEMS {
                            64 + listed / 4
                        } else {
                            TURN_LIMIT
                        };
                    let wanted = TAKE_BATCH.min(limit - items.len());
                    let batch = queue.take(wanted);
                    let full = batch.len() == wanted && items.len() + wanted < limit;
                    items.extend(batch);
                    if !full || turn.elapsed() >= TAKE_BUDGET {
                        break;
                    }
                }
                listed += items.len();
                results.append(&state, items);
                if queue.is_finished() {
                    // The worker sends its result before closing the queue;
                    // none means it panicked.
                    let result = done_receiver
                        .try_recv()
                        .unwrap_or_else(|_| Err(gettext("Comparison worker failed.")));
                    let (text, error) = {
                        let mut state = state.borrow_mut();
                        let cancelled = state
                            .cancel
                            .take()
                            .is_some_and(|token| token.is_cancelled());
                        if cancelled {
                            state.phase = Phase::Cancelled;
                            (
                                gettext("Comparison cancelled. Compare again to synchronize."),
                                false,
                            )
                        } else if let Err(error) = result {
                            state.phase = Phase::Failed(error.clone());
                            // Translators: {error} is the reason.
                            let text =
                                gettext("Comparison failed: {error}").fill(&[("error", &error)]);
                            (text, true)
                        } else {
                            state.phase = Phase::Done;
                            if state.revision == revision {
                                state.snapshot =
                                    Some((left.clone(), right.clone(), options.clone()));
                                state.row_options = Some(options.clone());
                                (compared_status(&state), false)
                            } else {
                                (gettext("Options changed. Compare again."), false)
                            }
                        }
                    };
                    view.status(&text, error);
                    view.refresh_counts();
                    view.refresh();
                    view.set_running(false);
                    update_summary(&state.borrow(), &summary, &sync);
                    return glib::ControlFlow::Break;
                }
                view.w::<gtk::Label>("progress_label").set_label(
                    // Translators: under the folders while comparing; {items}
                    // is a count such as "120 items".
                    &gettext("Comparing… {items} found")
                        .fill(&[("items", &plural_len(listed, "1 item", "{n} items"))]),
                );
                glib::ControlFlow::Continue
            });
        });
    }
    {
        let view = Rc::downgrade(&view);
        let parent = parent.downgrade();
        let window = host.downgrade();
        let close_host = close_host.clone();
        sync.connect_clicked(move |_| {
            let Some(view) = view.upgrade() else {
                return;
            };
            let state = view.state.borrow();
            let Some((left, right, options)) = &state.snapshot else {
                return;
            };
            let mut options = options.clone();
            if let Some(parent) = parent.upgrade() {
                let file_ops = parent.config_snapshot().file_ops;
                options.native_copy = file_ops.native_copy;
                options.verify = file_ops.verify_after_copy;
                options.buffer_size = lcmd_core::ops::clamp_buffer_size(file_ops.buffer_size_kib);
            }
            // The registry's local backend: through the elevation helper in an
            // elevated session.
            let local = parent.upgrade().map_or_else(
                || std::sync::Arc::new(lcmd_core::LocalVfs) as std::sync::Arc<dyn lcmd_core::Vfs>,
                |parent| parent.registry().local(),
            );
            let operations = match lcmd_core::plan_sync_with(
                local.as_ref(),
                &state.items,
                left,
                right,
                &options,
            ) {
                Ok(operations) if !operations.is_empty() => operations,
                Ok(_) => {
                    view.status(&gettext("No operations to perform."), false);
                    return;
                }
                Err(error) => {
                    // Translators: {error} is the reason.
                    let text = gettext("Cannot synchronize: {error}").fill(&[("error", &error)]);
                    drop(state);
                    view.state.borrow_mut().refused = true;
                    view.status(&text, true);
                    return;
                }
            };
            let totals = totals(&state.items);
            let roots = (left.clone(), right.clone());
            let items = state.items.clone();
            drop(state);
            let Some(parent) = parent.upgrade() else {
                return;
            };
            let Some(host) = window.upgrade() else {
                return;
            };
            // The operation policy decides per direction (the jobs check again).
            // Resolving file-system infos may block, so it runs on a worker.
            let registry = parent.registry();
            let view = view.clone();
            let close_host = close_host.clone();
            glib::spawn_future_local(async move {
                let (left, right) = roots.clone();
                let checked = gio::spawn_blocking(move || {
                    lcmd_core::sync::check_actions(&registry, &items, &left, &right)
                })
                .await;
                match checked {
                    Ok(Ok(())) => {}
                    Ok(Err(denial)) => {
                        // Translators: {error} is the reason.
                        let text = gettext("Cannot synchronize: {error}")
                            .fill(&[("error", &denial.reason)]);
                        view.state.borrow_mut().refused = true;
                        view.status(&text, true);
                        return;
                    }
                    Err(_) => return,
                }
                submit_sync(&parent, &host, &close_host, operations, roots, totals);
            });
        });
    }
    let content = widget::<gtk::Stack>(&builder, "stack");
    let escape_keys = gtk::ShortcutController::new();
    escape_keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::CallbackAction::new(move |_, _| {
            escape();
            glib::Propagation::Stop
        })),
    ));
    content.add_controller(escape_keys);
    view.refresh();
    let compare_button: gtk::Button = widget(&builder, "compare");
    if inline {
        crate::dialogs::dialog_defaults::activate_default_from_entries(&host);
        let first = left.clone();
        crate::window::inline_host::push(
            parent,
            crate::window::inline_host::InlinePage {
                id: PAGE_ID,
                name: n_!("Synchronize"),
                title: crate::window::inline_host::PageTitle::simple(&gettext(
                    "Synchronize folders",
                )),
                content: host.clone(),
                on_close: cancel_compare,
                confirm_close: Some(confirm_close),
                on_focus: Some(Rc::new(move || {
                    first.grab_focus();
                })),
                default_widget: Some(compare_button.upcast()),
                close_keys: crate::window::inline_host::escape_key,
                // The page handles Esc itself (stop, clear the filter, leave).
                escape_anywhere: false,
                // Alt+Left and Alt+Right mean "delete left/right" here.
                alt_left_back: false,
            },
        );
        crate::window::inline_host::focus_page(parent, PAGE_ID);
    } else {
        crate::dialogs::dialog_defaults::activate_default_from_entries(&content);
        window.set_default_widget(Some(&compare_button));
        window.present();
        left.grab_focus();
    }
    builder
}
