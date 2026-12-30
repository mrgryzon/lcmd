//! The Alt+F7 search window: a compact search bar (name, text, folder, a
//! filters popover with chips for what is set) above the results, and one
//! button that reads "Search" and turns into "Stop" while a search runs.
//!
//! Keys: Enter in any search field (re)starts the search; Esc stops a running
//! search, then closes the window or page; Down in a field moves into the
//! results; in the results Enter goes to the file, F3 views it, F4 edits it,
//! Shift+F10 or the Menu key opens the context menu, and typing filters the
//! list. Alt+N, Alt+T, Alt+D, Alt+F and Alt+R (configurable commands) jump to
//! the name, the text, the folder, the filters and the result filter. The
//! options are validated live: an invalid regular expression, number or date
//! shows an inline error and disables Search. The last used options and
//! recent name patterns are remembered.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::plural::plural_len;
use lcmd_core::{
    CancelToken, Entry, Location, Msg, SearchDiagnostic, SearchDiagnosticKind, SearchError,
    SearchEvent, Searcher,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::chooser::TooltipAway;
use crate::i18n::{Fill, gettext};
use crate::search::search_fields::{
    apply_recent, rebuild_recents, refresh_chips, set_text, show_problems, text, write_form,
};
pub(crate) use crate::search::search_fields::{read_form, widget};
use crate::search::search_form::{self, Chip, Form, ResultsInfo};
use crate::search::search_results::{Results, Row, relative_folder};
use crate::window::LcmdWindow;

static NEXT_RESULTS: AtomicU64 = AtomicU64::new(1);

/// The commands of the search window (shortcut-only, see
/// `commands/command_surfaces.rs`).
pub(crate) const FOCUS_NAME_ID: &str = "search.focus-name";
pub(crate) const FOCUS_TEXT_ID: &str = "search.focus-text";
pub(crate) const FOCUS_FOLDER_ID: &str = "search.focus-folder";
pub(crate) const FILTERS_ID: &str = "search.filters";
pub(crate) const FILTER_RESULTS_ID: &str = "search.filter-results";

struct State {
    cancel: Option<CancelToken>,
    generation: u64,
    running: bool,
    /// The options of the search that produced the results.
    form: Form,
    /// The status line of the finished search.
    summary: String,
}

fn results_text(count: usize) -> String {
    plural_len(count, "1 result", "{n} results")
}

fn issues_text(count: usize) -> String {
    plural_len(count, "1 issue", "{n} issues")
}

enum Message {
    Hit(Box<Row>),
    Diagnostic(SearchDiagnostic),
    Progress(String),
}

fn hit_message(
    hit: lcmd_core::SearchHit,
    backend: &dyn lcmd_core::Vfs,
    roots: &[String],
) -> Message {
    match backend.stat(&hit.location) {
        Ok(entry) => Message::Hit(Box::new(Row::new(entry, hit.snippet, roots))),
        Err(error) => Message::Diagnostic(SearchDiagnostic {
            location: hit.location,
            kind: SearchDiagnosticKind::Io,
            // Translators: {error} is the reason, for example "Permission denied".
            message: gettext("Could not read search result: {error}").fill(&[("error", &error)]),
        }),
    }
}

/// Results (and problems) waiting between the search thread and the window.
/// The bound keeps memory in check when the search finds entries faster than
/// the window lists them; the search then waits.
const QUEUE_CAPACITY: usize = 16 * 1024;
/// How long one turn of the result timer may spend taking results, so the
/// window keeps drawing and reacting to input however fast results arrive.
const TAKE_BUDGET: Duration = Duration::from_millis(8);
/// Results taken from the queue at a time within that budget.
const TAKE_BATCH: usize = 2048;
/// The most results one turn takes, whatever the budget allows.
const TURN_LIMIT: usize = 16 * 1024;
/// How often the window looks at the results waiting for it.
const POLL: Duration = Duration::from_millis(30);

/// Closes the result queue when the search thread ends, however it ends.
struct CloseOnDrop(Arc<lcmd_core::ResultQueue<Message>>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Opens the search; an already open inline search just takes the focus.
pub fn open(parent: &LcmdWindow) {
    if inline_search_active(parent) {
        focus_inline(parent);
        return;
    }
    let _ = create(parent, None);
}

// ---- Inline search: a page of the in-window host. ----

/// Whether the search is open inside the main window.
pub(crate) fn inline_search_active(window: &LcmdWindow) -> bool {
    crate::window::inline_host::is_active(window, "search")
}

fn focus_inline(window: &LcmdWindow) {
    if crate::window::inline_host::top_id(window) == Some("search") {
        crate::window::inline_host::focus_page(window, "search");
    }
}

fn inline_title(root: &str) -> crate::window::inline_host::PageTitle {
    let text = if root.is_empty() {
        gettext("Search")
    } else {
        // Translators: the title of the search page; {folder} is the folder searched in.
        gettext("Search — {folder}").fill(&[("folder", &root)])
    };
    crate::window::inline_host::PageTitle::simple(&text)
}

fn set_inline_title(window: &LcmdWindow, root: &str) {
    crate::window::inline_host::set_title(window, "search", &inline_title(root));
}

fn schedule_close_inline(window: &LcmdWindow) {
    crate::window::inline_host::request_close(window, "search");
}

/// Closes the inline search (and a viewer opened from it) and returns to the
/// panels with the focus where it was before.
pub(crate) fn close_inline(window: &LcmdWindow) {
    crate::window::inline_host::close(window, "search");
}

/// Re-opens the search that produced the result listing shown by `side`,
/// with the same options.
pub(crate) fn reopen_for(parent: &LcmdWindow, side: lcmd_core::Side) {
    if let Some(info) = search_form::results_info(&parent.location(side)) {
        let _ = create(parent, Some(info.form));
    }
}

/// Everything one open search window or page works with.
struct Ctx {
    builder: gtk::Builder,
    results: Rc<Results>,
    state: RefCell<State>,
    parent: glib::WeakRef<LcmdWindow>,
    /// The toplevel that owns dialogs and the clipboard.
    host: glib::WeakRef<gtk::Window>,
    inline: bool,
    chips: RefCell<Vec<Chip>>,
}

impl Ctx {
    fn w<T: IsA<glib::Object>>(&self, id: &str) -> T {
        widget(&self.builder, id)
    }

    fn running(&self) -> bool {
        self.state.borrow().running
    }

    fn show_page(&self, name: &str) {
        let stack: gtk::Stack = self.w("results_stack");
        if stack.visible_child_name().as_deref() != Some(name) {
            stack.set_visible_child_name(name);
        }
    }

    fn show_empty(&self, icon: &str, title: &str, description: &str) {
        let page: adw::StatusPage = self.w("empty");
        page.set_icon_name(Some(icon));
        page.set_title(title);
        // The description is markup, errors quote paths and patterns.
        page.set_description(Some(&glib::markup_escape_text(description)));
        self.show_page("empty");
    }

    fn set_running(&self, running: bool) {
        let stack: gtk::Stack = self.w("start_stack");
        let start: gtk::Button = self.w("start");
        let stop: gtk::Button = self.w("stop");
        let revealer: gtk::Revealer = self.w("progress_revealer");
        stop.set_sensitive(running);
        revealer.set_reveal_child(running);
        if running {
            start.set_sensitive(false);
            stack.set_visible_child_name("stop");
        } else {
            stack.set_visible_child_name("search");
            show_problems(&self.builder, false);
        }
    }

    /// Stops the running search; its results so far stay.
    fn stop(&self) {
        if let Some(cancel) = &self.state.borrow().cancel {
            cancel.cancel();
        }
    }

    /// Stops a running search for good (the window or page goes away) and
    /// frees the results.
    fn cleanup(&self) {
        {
            let mut state = self.state.borrow_mut();
            if let Some(cancel) = state.cancel.take() {
                cancel.cancel();
            }
            state.generation += 1;
            state.running = false;
        }
        self.results.clear();
    }

    fn close_host(&self) {
        if self.inline {
            if let Some(parent) = self.parent.upgrade() {
                schedule_close_inline(&parent);
            }
        } else if let Some(window) = self.host.upgrade() {
            window.close();
        }
    }

    /// Puts the focus where a returning user wants it: the results when there
    /// are any, else the name.
    fn focus_start(&self) {
        if self.results.shown() > 0 {
            self.results.focus();
        } else {
            self.w::<gtk::Widget>("mask").grab_focus();
        }
    }

    /// Esc: stop a running search; else clear the filter of the results;
    /// else close the window or page.
    fn escape(&self) {
        let filter: gtk::SearchEntry = self.w("results_filter");
        if self.running() {
            self.stop();
        } else if !filter.text().is_empty() {
            filter.set_text("");
            self.results.focus();
        } else {
            self.close_host();
        }
    }

    fn status(&self, text: &str) {
        self.w::<gtk::Label>("status").set_label(text);
    }

    /// The status line with the result filter in effect: "3 of 20 results".
    fn show_filter_status(&self) {
        if self.running() {
            return;
        }
        let filter = self.w::<gtk::SearchEntry>("results_filter").text();
        if filter.trim().is_empty() {
            let summary = self.state.borrow().summary.clone();
            if !summary.is_empty() {
                self.status(&summary);
            }
        } else {
            self.status(
                // Translators: status line while the results are filtered;
                // {shown} is the number of results shown, {results} a count
                // such as "20 results".
                &gettext("{shown} of {results}").fill(&[
                    ("shown", &self.results.shown()),
                    ("results", &results_text(self.results.total() as usize)),
                ]),
            );
        }
    }

    // ---- Actions on results. ----

    fn go(&self) {
        let (Some(parent), Some(entry)) = (self.parent.upgrade(), self.results.current()) else {
            return;
        };
        // Also a member of an archive or a file of a server.
        if let Some(directory) = lcmd_core::parent_location(&entry.location) {
            let side = parent.active();
            parent.dispatch(Msg::Navigate(directory));
            parent.select_location_when_loaded(side, entry.location);
            self.close_host();
        }
    }

    fn view(&self) {
        if let (Some(parent), Some(entry)) = (self.parent.upgrade(), self.results.current()) {
            crate::viewer::viewer_integration::open_location(&parent, &entry.location);
        }
    }

    fn edit(&self) {
        if let (Some(parent), Some(entry)) = (self.parent.upgrade(), self.results.current())
            && let Location::Local(path) = &entry.location
            && path.is_file()
        {
            parent.interactions().open_in_editor(path);
        }
    }

    fn copy_path(&self) {
        let paths: Vec<String> = self
            .results
            .selected()
            .iter()
            .map(|entry| entry.location.to_string())
            .collect();
        if let Some(window) = self.host.upgrade()
            && !paths.is_empty()
        {
            window.clipboard().set_text(&paths.join("\n"));
        }
    }

    /// Lists `entries` in the active panel (as a virtual folder) and closes
    /// the search.
    fn feed(&self, entries: Vec<Entry>) {
        let Some(parent) = self.parent.upgrade() else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        // The panel's cursor goes to the result the search window was on.
        let selected = self
            .results
            .current()
            .map(|entry| entry.location)
            .filter(|location| entries.iter().any(|entry| entry.location == *location));
        let form = self.state.borrow().form.clone();
        let side = parent.active();
        let current = parent.location(side);
        // Feeding from a results listing leaves back to the same folder.
        let origin = search_form::results_info(&current).map_or(current, |info| info.origin);
        crate::panel::results_view::forget_unreachable(&parent);
        let id = format!("search-{}", NEXT_RESULTS.fetch_add(1, Ordering::Relaxed));
        search_form::register_results(&id, ResultsInfo { form, origin });
        let location = Location::Virtual { id };
        parent.registry().register(
            location.clone(),
            Arc::new(lcmd_core::MemoryVfs::new(entries)),
        );
        parent.dispatch(Msg::Navigate(location));
        if let Some(selected) = selected {
            parent.select_location_when_loaded(side, selected);
        }
        self.close_host();
    }

    // ---- Running a search. ----

    #[allow(clippy::too_many_lines)]
    fn start(self: &Rc<Self>) {
        let form = read_form(&self.builder);
        let Ok(query) = form.to_query() else {
            show_problems(&self.builder, false);
            return;
        };
        let Some((registry, comments)) = self
            .parent
            .upgrade()
            .map(|window| (window.registry(), window.config_snapshot().comments))
        else {
            return;
        };
        let mut query = query;
        query.comment = query.comment.take().map(|filter| {
            filter.with_storage(
                if comments.storage == lcmd_core::CommentStorage::Xattr
                    && lcmd_core::comments::xattr::supported()
                {
                    lcmd_core::CommentStorage::Xattr
                } else {
                    lcmd_core::CommentStorage::DescriptIon
                },
                comments.legacy_code_page(),
            )
        });
        search_form::remember(&form);
        rebuild_recents(&self.builder);
        if self.inline
            && let Some(parent) = self.parent.upgrade()
        {
            set_inline_title(&parent, &form.root);
        }
        let generation = {
            let mut state = self.state.borrow_mut();
            if let Some(cancel) = state.cancel.take() {
                cancel.cancel();
            }
            state.generation += 1;
            state.running = true;
            state.summary.clear();
            state.form = form.clone();
            state.generation
        };
        let cancel = CancelToken::default();
        self.state.borrow_mut().cancel = Some(cancel.clone());
        self.results.clear();
        self.results.set_has_matches(query.content.is_some());
        self.w::<gtk::SearchEntry>("results_filter").set_text("");
        self.w::<gtk::Label>("status").remove_css_class("error");
        self.status(&gettext("Searching…"));
        self.w::<gtk::Label>("progress_label")
            .set_label(&gettext("Starting…"));
        self.show_empty(
            "system-search-symbolic",
            &gettext("Searching…"),
            &gettext("No matches yet."),
        );
        self.set_running(true);

        let roots: Vec<String> = query.roots.iter().map(ToString::to_string).collect();
        let queue = Arc::new(lcmd_core::ResultQueue::new(QUEUE_CAPACITY));
        let (completion_sender, completion_receiver) = mpsc::channel();
        {
            let queue = queue.clone();
            let roots = roots.clone();
            std::thread::spawn(move || {
                // Closed last, also when the search panics, so the window
                // always learns that the results ended.
                let _close = CloseOnDrop(queue.clone());
                let result = Searcher.search_with_registry(&query, &cancel, &registry, |event| {
                    let message = match event {
                        // Read by the backend of the hit: a member of an
                        // archive, or the elevation helper's local files.
                        SearchEvent::Hit(hit) => {
                            let backend = registry.resolve(&hit.location);
                            hit_message(hit, backend.as_ref(), &roots)
                        }
                        SearchEvent::Diagnostic(diagnostic) => Message::Diagnostic(diagnostic),
                        SearchEvent::Progress(location) => Message::Progress(location.to_string()),
                    };
                    // A closed queue means the window went away.
                    if !queue.push(message, &cancel) {
                        cancel.cancel();
                    }
                });
                let _ = completion_sender.send(result);
            });
        }
        let ctx = self.clone();
        let began = Instant::now();
        let mut diagnostics = 0usize;
        let mut last_error = String::new();
        let single_root = (roots.len() == 1).then(|| roots[0].clone());
        glib::timeout_add_local(POLL, move || {
            if ctx.host.upgrade().is_none() || ctx.state.borrow().generation != generation {
                queue.close();
                return glib::ControlFlow::Break;
            }
            // Everything taken in this turn is shown with one model change.
            let turn = Instant::now();
            let mut rows = Vec::new();
            let mut taken = 0;
            let mut folder = None;
            loop {
                let wanted = TAKE_BATCH.min(TURN_LIMIT - taken);
                let batch = queue.take(wanted);
                taken += batch.len();
                let full = batch.len() == wanted && taken < TURN_LIMIT;
                for message in batch {
                    match message {
                        Message::Hit(row) => rows.push(*row),
                        Message::Diagnostic(diagnostic) => {
                            diagnostics += 1;
                            last_error = format!("{}: {}", diagnostic.location, diagnostic.message);
                        }
                        Message::Progress(path) => folder = Some(path),
                    }
                }
                if !full || turn.elapsed() >= TAKE_BUDGET {
                    break;
                }
            }
            if !rows.is_empty() {
                let first = ctx.results.total() == 0;
                ctx.results.append(rows);
                ctx.show_page("results");
                // Enter, F3 and "Go to file" work on the first result at once.
                if first && ctx.results.selection.selection().is_empty() {
                    ctx.results.selection.select_item(0, true);
                }
            }
            if let Some(folder) = folder {
                let shown = single_root
                    .as_deref()
                    .map_or_else(|| folder.clone(), |root| relative_folder(&folder, root));
                ctx.w::<gtk::Label>("progress_label").set_label(
                    // Translators: the line under the search bar while searching;
                    // {folder} is the folder being searched.
                    &gettext("Searching in {folder}").fill(&[("folder", &shown)]),
                );
            }
            let results = results_text(ctx.results.total() as usize);
            if queue.is_finished() {
                // The thread sends its result before closing the queue;
                // none means it panicked.
                let result = completion_receiver.try_recv().ok();
                ctx.finish(result, &results, began, diagnostics, &last_error);
                return glib::ControlFlow::Break;
            }
            let seconds =
                lcmd_core::units::localize_decimal(format!("{:.1}", began.elapsed().as_secs_f64()));
            let issues = issues_text(diagnostics);
            ctx.status(&if diagnostics == 0 {
                // Translators: status line while searching; {results} is a count
                // such as "3 results", {seconds} the elapsed time, {issues} a count
                // such as "0 issues".
                gettext("{results} · {seconds}s · {issues}").fill(&[
                    ("results", &results),
                    ("seconds", &seconds),
                    ("issues", &issues),
                ])
            } else {
                // Translators: like the previous status line; {error} is the last problem.
                gettext("{results} · {seconds}s · {issues} · last: {error}").fill(&[
                    ("results", &results),
                    ("seconds", &seconds),
                    ("issues", &issues),
                    ("error", &last_error),
                ])
            });
            glib::ControlFlow::Continue
        });
    }

    /// The search ended (or was stopped): final status line and, without
    /// results, the empty state saying why.
    fn finish(
        &self,
        result: Option<Result<lcmd_core::SearchStats, SearchError>>,
        results: &str,
        began: Instant,
        diagnostics: usize,
        last_error: &str,
    ) {
        {
            let mut state = self.state.borrow_mut();
            state.cancel = None;
            state.running = false;
        }
        self.set_running(false);
        let summary = match &result {
            // Translators: status line after a search; {results} is
            // a count such as "3 results", {scanned} the number of
            // entries looked at.
            Some(Ok(stats)) => gettext("{results} · {scanned} scanned")
                .fill(&[("results", &results), ("scanned", &stats.entries_scanned)]),
            // Translators: status line after a failed search; {results}
            // is a count such as "3 results", {error} the reason.
            Some(Err(error)) => {
                gettext("{results} · {error}").fill(&[("results", &results), ("error", error)])
            }
            None => gettext("{results} · search worker failed").fill(&[("results", &results)]),
        };
        let seconds =
            lcmd_core::units::localize_decimal(format!("{:.1}", began.elapsed().as_secs_f64()));
        let line = if diagnostics == 0 {
            // Translators: end of the status line; {summary} is the
            // text before, {seconds} the duration (for example 1.5).
            gettext("{summary} · {seconds}s").fill(&[("summary", &summary), ("seconds", &seconds)])
        } else {
            // Translators: {summary} is the text before, {seconds}
            // the duration, {issues} a count such as "2 issues",
            // {error} the last problem.
            gettext("{summary} · {seconds}s · {issues}, last: {error}").fill(&[
                ("summary", &summary),
                ("seconds", &seconds),
                ("issues", &issues_text(diagnostics)),
                ("error", &last_error),
            ])
        };
        self.state.borrow_mut().summary.clone_from(&line);
        self.status(&line);
        if self.results.total() > 0 {
            self.show_page("results");
            return;
        }
        match result {
            Some(Err(SearchError::Cancelled)) => self.show_empty(
                "process-stop-symbolic",
                &gettext("Search stopped"),
                &gettext("The search was stopped before it found anything."),
            ),
            Some(Err(error)) => self.show_empty(
                "dialog-error-symbolic",
                &gettext("The search failed"),
                &error.to_string(),
            ),
            None => self.show_empty(
                "dialog-error-symbolic",
                &gettext("The search failed"),
                &gettext("The search stopped unexpectedly."),
            ),
            Some(Ok(_)) => {
                let description = if diagnostics == 0 {
                    gettext("Try another name or text, or remove some filters.")
                } else {
                    // Translators: {issues} is a count such as "2 issues", {error} the last problem.
                    gettext("Nothing was found, and the search had {issues}. The last: {error}")
                        .fill(&[
                            ("issues", &issues_text(diagnostics)),
                            ("error", &last_error),
                        ])
                };
                self.show_empty("edit-find-symbolic", &gettext("No results"), &description);
            }
        }
    }
}

/// Whether a key event is a binding of the search-window command `id`.
fn is_binding(
    window: &LcmdWindow,
    id: &str,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    let configured = window.keymap_bindings();
    let bindings = if id.starts_with("search.") {
        lcmd_app::command_surfaces::shortcut_only_bindings(id, &configured)
    } else {
        lcmd_app::command_surfaces::effective_accels(&configured)
            .remove(id)
            .unwrap_or_default()
    };
    bindings.iter().any(|accelerator| {
        crate::viewer::navigation::accelerator_matches(accelerator, key, modifiers)
    })
}

fn results_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let open = gio::Menu::new();
    open.append(Some(&gettext("Go to file")), Some("results.go"));
    open.append(Some(&gettext("View")), Some("results.view"));
    open.append(Some(&gettext("Edit")), Some("results.edit"));
    menu.append_section(None, &open);
    let copy = gio::Menu::new();
    copy.append(Some(&gettext("Copy path")), Some("results.copy-path"));
    menu.append_section(None, &copy);
    let panel = gio::Menu::new();
    panel.append(
        Some(&gettext("Show selected in panel")),
        Some("results.show-selected"),
    );
    panel.append(
        Some(&gettext("Show all in panel")),
        Some("results.show-all"),
    );
    menu.append_section(None, &panel);
    menu
}

/// The box around the list, which holds the result actions and the context
/// menu: a `ColumnView` does not resize its popovers, so a menu of its own
/// kept the height it had before its items were styled and cut off the last
/// one.
fn menu_holder(results: &gtk::ColumnView) -> Option<gtk::Widget> {
    results.ancestor(gtk::Box::static_type())
}

/// Opens the context menu of the results at `at` (in the coordinates of the
/// list).
fn popup_results_menu(results: &gtk::ColumnView, at: gtk::gdk::Rectangle) {
    let popover = gtk::PopoverMenu::from_model(Some(&results_menu()));
    let Some(holder) = menu_holder(results) else {
        return;
    };
    let origin = gtk::graphene::Point::new(0.0, 0.0);
    #[allow(clippy::cast_possible_truncation)]
    let (left, top) = results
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

/// Installs the `results.*` actions (the context menu and the buttons).
fn install_actions(ctx: &Rc<Ctx>, content: &gtk::Widget) {
    let group = gio::SimpleActionGroup::new();
    let add = |name: &str, run: Rc<dyn Fn(&Ctx)>| {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(ctx);
        action.connect_activate(move |_, _| {
            if let Some(ctx) = weak.upgrade() {
                run(&ctx);
            }
        });
        group.add_action(&action);
        action
    };
    let enabled = [
        add("go", Rc::new(Ctx::go)),
        add("view", Rc::new(Ctx::view)),
        add("edit", Rc::new(Ctx::edit)),
        add("copy-path", Rc::new(Ctx::copy_path)),
        add(
            "show-selected",
            Rc::new(|ctx: &Ctx| ctx.feed(ctx.results.selected())),
        ),
    ];
    add("show-all", Rc::new(|ctx: &Ctx| ctx.feed(ctx.results.all())));
    // The actions on the selected result need one.
    let update = {
        move |selection: &gtk::MultiSelection| {
            let any = !selection.selection().is_empty();
            for action in &enabled {
                action.set_enabled(any);
            }
        }
    };
    update(&ctx.results.selection);
    ctx.results
        .selection
        .connect_selection_changed(move |selection, _, _| update(selection));
    // On the list itself: the lists of GTK have an action muxer of their own,
    // which does not follow a group added later to a widget above it.
    content.insert_action_group("results", Some(&group));
}

/// Keys and pointer of the result list.
fn install_result_input(ctx: &Rc<Ctx>) {
    let view = ctx.results.view.clone();
    {
        let weak = Rc::downgrade(ctx);
        view.connect_activate(move |_, _| {
            if let Some(ctx) = weak.upgrade() {
                ctx.go();
            }
        });
    }
    let click = gtk::GestureClick::new();
    click.set_button(3);
    {
        let results = view.downgrade();
        click.connect_pressed(move |gesture, _, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            if let Some(results) = results.upgrade() {
                popup_results_menu(&results, point(x, y));
            }
        });
    }
    view.add_controller(click);
}

#[allow(clippy::too_many_lines)]
pub(crate) fn create(parent: &LcmdWindow, initial: Option<Form>) -> gtk::Builder {
    let builder = gtk::Builder::from_resource("/io/github/mrgryzon/lcmd/ui/generated/search.ui");
    crate::dialogs::popover_keys::space_activates_rows(&widget(&builder, "filters_popover"));
    let window: gtk::Window = widget(&builder, "search_window");
    let inline = parent.config_snapshot().search.open_in == lcmd_core::ViewerOpenIn::WindowOverlay;
    if inline && inline_search_active(parent) {
        // A new search replaces the one shown inline.
        close_inline(parent);
    }
    // The window that owns dialogs, the clipboard and the default button.
    let host: gtk::Window = if inline {
        parent.clone().upcast()
    } else {
        window.set_transient_for(Some(parent));
        window.clone()
    };
    let reopened = initial.is_some();
    let mut form = initial
        .or_else(|| search_form::prefs().last)
        .unwrap_or_default();
    if !reopened && let Location::Local(path) = parent.location(parent.active()) {
        form.root = path.to_string_lossy().into_owned();
    }
    write_form(&builder, &form);
    let results_view: gtk::ColumnView = widget(&builder, "results");
    crate::a11y::name_list(&results_view, &gettext("Search results"));
    let results = Results::new(&results_view);
    let ctx = Rc::new(Ctx {
        builder: builder.clone(),
        results,
        state: RefCell::new(State {
            cancel: None,
            generation: 0,
            running: false,
            form: Form::default(),
            summary: String::new(),
        }),
        parent: parent.downgrade(),
        host: host.downgrade(),
        inline,
        chips: RefCell::new(Vec::new()),
    });
    let content: gtk::Widget = window.child().expect("search content");
    ctx.show_page("empty");
    if let Some(holder) = menu_holder(&ctx.results.view) {
        install_actions(&ctx, &holder);
    }
    install_result_input(&ctx);

    // Live validation: any edit re-checks the options and the chips.
    let changed: Rc<dyn Fn()> = {
        let ctx = Rc::downgrade(&ctx);
        Rc::new(move || {
            if let Some(ctx) = ctx.upgrade() {
                let running = ctx.running();
                show_problems(&ctx.builder, running);
                refresh_chips(&ctx.builder, &ctx.chips);
            }
        })
    };
    // A drop-down is labelled by its shown item unless that relation is reset.
    for (id, text) in [
        ("name_mode", gettext("How the file name is matched")),
        ("content_mode", gettext("How the text is matched")),
    ] {
        crate::a11y::label(&widget::<gtk::DropDown>(&builder, id), &text);
    }
    crate::search::search_fields::on_any_change(&builder, &changed);
    refresh_chips(&builder, &ctx.chips);

    // Recent name patterns.
    rebuild_recents(&builder);
    {
        // The builder holds every widget of the search: a handler of one of
        // them that held it too would keep them all for good.
        let weak = builder.downgrade();
        widget::<gtk::ListBox>(&builder, "recents_list").connect_row_activated({
            move |_, row| {
                let Some(builder) = weak.upgrade() else {
                    return;
                };
                let recents = search_form::prefs().recent_names;
                let index = usize::try_from(row.index()).unwrap_or(usize::MAX);
                if let Some(pattern) = recents.get(index) {
                    apply_recent(&builder, pattern);
                } else if index == recents.len() && !recents.is_empty() {
                    search_form::clear_recent_names();
                    rebuild_recents(&builder);
                }
                widget::<gtk::MenuButton>(&builder, "recents").popdown();
                widget::<gtk::Widget>(&builder, "mask").grab_focus();
            }
        });
    }

    // Folder picker.
    {
        let weak = builder.downgrade();
        let window = host.downgrade();
        widget::<gtk::Button>(&builder, "root_browse").connect_clicked({
            move |button| {
                let Some(builder) = weak.upgrade() else {
                    return;
                };
                let dialog = gtk::FileDialog::new();
                dialog.set_title(&gettext("Search in folder"));
                let current = text(&builder, "root");
                if !current.is_empty() {
                    dialog.set_initial_folder(Some(&gio::File::for_path(current.trim())));
                }
                let builder = builder.clone();
                let quiet = TooltipAway::of(button);
                dialog.select_folder(
                    window.upgrade().as_ref(),
                    None::<&gio::Cancellable>,
                    move |result| {
                        drop(quiet);
                        if let Some(path) = result.ok().and_then(|file| file.path()) {
                            set_text(&builder, "root", &path.to_string_lossy());
                        }
                    },
                );
            }
        });
    }

    // Starting and stopping: the button, and Enter in any field.
    {
        let weak = Rc::downgrade(&ctx);
        widget::<gtk::Button>(&builder, "start").connect_clicked({
            let weak = weak.clone();
            move |_| {
                if let Some(ctx) = weak.upgrade()
                    && !ctx.running()
                {
                    ctx.start();
                }
            }
        });
        let weak_stop = weak.clone();
        widget::<gtk::Button>(&builder, "stop").connect_clicked(move |_| {
            if let Some(ctx) = weak_stop.upgrade() {
                ctx.stop();
            }
        });
        // Enter in a field (re)starts the search, also while one runs.
        let activate = {
            let weak = weak.clone();
            move || {
                if let Some(ctx) = weak.upgrade() {
                    widget::<gtk::MenuButton>(&ctx.builder, "filters_button").popdown();
                    ctx.start();
                }
            }
        };
        for id in ["mask", "content", "root"] {
            let activate = activate.clone();
            widget::<gtk::Entry>(&builder, id).connect_activate(move |_| activate());
        }
        for id in [
            "extra_roots",
            "depth",
            "exclude",
            "comment",
            "min_size",
            "max_size",
            "min_date",
            "max_date",
        ] {
            let activate = activate.clone();
            widget::<adw::EntryRow>(&builder, id).connect_entry_activated(move |_| activate());
        }
    }
    // Down in a field of the bar moves into the results.
    for id in ["mask", "content", "root"] {
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&ctx);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let plain = modifiers.is_empty();
            if plain
                && matches!(key, gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down)
                && let Some(ctx) = weak.upgrade()
                && ctx.results.shown() > 0
            {
                ctx.results.focus();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        widget::<gtk::Widget>(&builder, id).add_controller(keys);
    }

    // The buttons under the results.
    {
        let weak = Rc::downgrade(&ctx);
        widget::<gtk::Button>(&builder, "go").connect_clicked({
            let weak = weak.clone();
            move |_| {
                if let Some(ctx) = weak.upgrade() {
                    ctx.go();
                }
            }
        });
        widget::<gtk::Button>(&builder, "feed").connect_clicked(move |_| {
            if let Some(ctx) = weak.upgrade() {
                ctx.feed(ctx.results.all());
            }
        });
    }

    // With no result there is nothing to go to or to show.
    {
        let go = widget::<gtk::Button>(&builder, "go");
        let feed = widget::<gtk::Button>(&builder, "feed");
        let follow = move |model: &gtk::MultiSelection| {
            let any = model.n_items() > 0;
            go.set_sensitive(any);
            feed.set_sensitive(any);
        };
        follow(&ctx.results.selection);
        ctx.results
            .selection
            .connect_items_changed(move |model, _, _, _| follow(model));
    }

    // The filter of the results: typing in the list reaches it.
    {
        let filter: gtk::SearchEntry = widget(&builder, "results_filter");
        filter.set_key_capture_widget(Some(&results_view));
        let weak = Rc::downgrade(&ctx);
        filter.connect_search_changed({
            let weak = weak.clone();
            move |entry| {
                if let Some(ctx) = weak.upgrade() {
                    ctx.results.set_filter_text(&entry.text());
                    ctx.show_filter_status();
                }
            }
        });
        // Esc in the filter is the search's Esc: it clears the filter first.
        filter.connect_stop_search(move |_| {
            if let Some(ctx) = weak.upgrade() {
                ctx.escape();
            }
        });
    }

    // Keys of the whole content: the search commands (Alt+N and so on), and
    // F3, F4 and the menu keys when the list has the focus.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let weak = Rc::downgrade(&ctx);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(ctx) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let Some(parent) = ctx.parent.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let in_list = ctx
                .host
                .upgrade()
                .and_then(|host| gtk::prelude::GtkWindowExt::focus(&host))
                .is_some_and(|focus| focus.is_ancestor(&ctx.results.view));
            let focus = |id: &str| {
                widget::<gtk::MenuButton>(&ctx.builder, "filters_button").popdown();
                widget::<gtk::Widget>(&ctx.builder, id).grab_focus();
            };
            if modifiers
                .intersects(gtk::gdk::ModifierType::ALT_MASK | gtk::gdk::ModifierType::CONTROL_MASK)
            {
                if is_binding(&parent, FOCUS_NAME_ID, key, modifiers) {
                    focus("mask");
                } else if is_binding(&parent, FOCUS_TEXT_ID, key, modifiers) {
                    focus("content");
                } else if is_binding(&parent, FOCUS_FOLDER_ID, key, modifiers) {
                    focus("root");
                } else if is_binding(&parent, FILTERS_ID, key, modifiers) {
                    widget::<gtk::MenuButton>(&ctx.builder, "filters_button").popup();
                } else if is_binding(&parent, FILTER_RESULTS_ID, key, modifiers) {
                    focus("results_filter");
                } else {
                    return glib::Propagation::Proceed;
                }
                return glib::Propagation::Stop;
            }
            let menu_key = key == gtk::gdk::Key::Menu
                || key == gtk::gdk::Key::F10 && modifiers == gtk::gdk::ModifierType::SHIFT_MASK;
            if in_list && menu_key {
                let area = host_focus_rectangle(&ctx).unwrap_or_else(|| point(24.0, 24.0));
                popup_results_menu(&ctx.results.view, area);
                return glib::Propagation::Stop;
            }
            if ctx.results.current().is_some() {
                if is_binding(&parent, "file.view", key, modifiers) {
                    ctx.view();
                    return glib::Propagation::Stop;
                }
                if is_binding(&parent, "file.edit", key, modifiers) {
                    ctx.edit();
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }
    // Esc: stop a running search first, close the window or page when idle.
    let escape = gtk::ShortcutController::new();
    {
        let weak = Rc::downgrade(&ctx);
        escape.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::CallbackAction::new(move |_, _| {
                if let Some(ctx) = weak.upgrade() {
                    ctx.escape();
                }
                glib::Propagation::Stop
            })),
        ));
    }
    // The viewer opened from a result is the viewer's: F3 reaches it first.
    // It alone holds the context while the search is open, and lets go of it
    // with the closing: the window it is attached to is one of its widgets.
    let cleanup: Rc<dyn Fn()> = {
        let ctx = RefCell::new(Some(ctx.clone()));
        Rc::new(move || {
            let ctx = ctx.take();
            if let Some(ctx) = ctx {
                ctx.cleanup();
            }
        })
    };
    {
        let cleanup = cleanup.clone();
        window.connect_close_request(move |_| {
            cleanup();
            glib::Propagation::Proceed
        });
    }
    if inline {
        content.add_controller(keys);
        content.add_controller(escape);
        window.set_child(None::<&gtk::Widget>);
        window.destroy();
        content.set_hexpand(true);
        content.set_vexpand(true);
        show_problems(&builder, false);
        host.set_focus_visible(true);
        let root = read_form(&builder).root;
        let weak = Rc::downgrade(&ctx);
        crate::window::inline_host::push(
            parent,
            crate::window::inline_host::InlinePage {
                id: "search",
                name: lcmd_core::n_!("Search"),
                title: inline_title(&root),
                content,
                on_close: cleanup.clone(),
                confirm_close: None,
                on_focus: Some(Rc::new(move || {
                    if let Some(ctx) = weak.upgrade() {
                        ctx.focus_start();
                    }
                })),
                default_widget: Some(widget::<gtk::Widget>(&builder, "start")),
                close_keys: crate::window::inline_host::escape_key,
                escape_anywhere: false,
                alt_left_back: true,
            },
        );
    } else {
        content.add_controller(keys);
        window.add_controller(escape);
        show_problems(&builder, false);
        window.set_focus_visible(true);
        window.set_default_widget(Some(&widget::<gtk::Widget>(&builder, "start")));
        window.present();
    }
    widget::<gtk::Widget>(&builder, "mask").grab_focus();
    #[cfg(test)]
    LAST.with(|last| *last.borrow_mut() = Some((builder.downgrade(), CREATED.get() + 1)));
    #[cfg(test)]
    CREATED.set(CREATED.get() + 1);
    builder
}

/// The rectangle of the focused row in the coordinates of the result list.
fn host_focus_rectangle(ctx: &Ctx) -> Option<gtk::gdk::Rectangle> {
    let host = ctx.host.upgrade()?;
    let focus = gtk::prelude::GtkWindowExt::focus(&host)?;
    let bounds = focus.compute_bounds(&ctx.results.view)?;
    Some(point(
        f64::from(bounds.x()) + 16.0,
        f64::from(bounds.y() + bounds.height() / 2.0),
    ))
}

/// A one-pixel rectangle at `x`, `y`.
#[allow(clippy::cast_possible_truncation)]
fn point(x: f64, y: f64) -> gtk::gdk::Rectangle {
    gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)
}

#[cfg(test)]
thread_local! {
    static LAST: RefCell<Option<(glib::WeakRef<gtk::Builder>, usize)>> = const { RefCell::new(None) };
    static CREATED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The most recently created search window, while it is open, and how many
/// were created.
#[cfg(test)]
pub(crate) fn last_window() -> Option<(gtk::Builder, usize)> {
    LAST.with_borrow(|last| {
        last.as_ref()
            .and_then(|(builder, count)| Some((builder.upgrade()?, *count)))
    })
}

/// The query for the options currently in the widgets.
#[cfg(test)]
fn query(builder: &gtk::Builder) -> Result<lcmd_core::SearchQuery, String> {
    read_form(builder).to_query().map_err(|problems| {
        problems
            .first()
            .map_or_else(String::new, |problem| problem.message.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::patience::PATIENCE;
    use lcmd_core::{AppState, Side};

    struct Fixture(std::path::PathBuf);

    impl Fixture {
        fn new() -> Self {
            let parent = std::env::temp_dir();
            for attempt in 0..1000 {
                let path = parent.join(format!("lcmd-search-ui-{}-{attempt}", std::process::id()));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("could not create fixture: {error}"),
                }
            }
            panic!("could not create a unique search fixture");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_result_produces_diagnostic() {
        let fixture = Fixture::new();
        let location = Location::local(fixture.0.join("missing"));
        let hit = lcmd_core::SearchHit {
            location: location.clone(),
            name: "missing".into(),
            kind: lcmd_core::EntryKind::File,
            size: 0,
            modified: None,
            matched_content: false,
            snippet: None,
        };
        assert!(
            matches!(hit_message(hit, &lcmd_core::LocalVfs, &[]), Message::Diagnostic(diagnostic)
            if diagnostic.location == location && !diagnostic.message.is_empty())
        );
    }

    /// Looks after every main loop iteration, not after draining the loop:
    /// listing and sorting tens of thousands of files keeps it busy long after
    /// the condition holds, for more than the limit when the host is busy.
    fn wait(mut ready: impl FnMut() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !ready() {
            assert!(Instant::now() < deadline, "timed out waiting for search UI");
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn hits(builder: &gtk::Builder) -> u32 {
        widget::<gtk::ColumnView>(builder, "results")
            .model()
            .unwrap()
            .n_items()
    }

    #[test]
    #[ignore = "requires a graphical display and a dedicated GTK thread"]
    fn search_go_feed_copy_delete_and_stop() {
        go_feed_copy_delete_and_stop(true);
    }

    #[test]
    #[ignore = "requires a graphical display and a dedicated GTK thread"]
    fn separate_search_go_feed_copy_delete_and_stop() {
        go_feed_copy_delete_and_stop(false);
    }

    #[allow(clippy::too_many_lines)]
    fn go_feed_copy_delete_and_stop(inline: bool) {
        gtk::init().expect("run under Xvfb or another display");
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.searchtest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        let destination = fixture.0.join("destination");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(source.join("match.txt"), "foo").unwrap();
        std::fs::write(source.join("no.txt"), "bar").unwrap();
        std::fs::write(source.join("other.md"), "foo").unwrap();
        // More files than the queue and one turn of the window hold, so the
        // search is still running when the first results show.
        for index in 0..QUEUE_CAPACITY + TURN_LIMIT + 1000 {
            std::fs::write(source.join(format!("{index}.dat")), "fixture").unwrap();
        }
        let mut config = lcmd_core::Config::default();
        if !inline {
            config.search.open_in = lcmd_core::ViewerOpenIn::SeparateWindow;
        }
        let parent = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&source), Location::local(&destination)),
            crate::window::WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(None)),
            },
        );
        parent.present();
        assert!(parent.lookup_action("file-search").is_some());
        let builder = create(&parent, None);
        widget::<adw::EntryRow>(&builder, "extra_roots").set_text(&destination.to_string_lossy());
        assert_eq!(query(&builder).unwrap().roots.len(), 2);
        widget::<adw::EntryRow>(&builder, "extra_roots").set_text("");
        widget::<adw::EntryRow>(&builder, "exclude").set_text("*.dat;*.md");
        let excludes = query(&builder).unwrap().exclude;
        assert_eq!(excludes.len(), 2);
        assert!(excludes[0].matches("test.dat"));
        assert!(!excludes[0].matches("test.txt"));
        widget::<adw::EntryRow>(&builder, "exclude").set_text("");
        let start: gtk::Button = widget(&builder, "start");
        let stop: gtk::Button = widget(&builder, "stop");
        let results_buttons =
            || ["go", "feed"].map(|id| widget::<gtk::Button>(&builder, id).is_sensitive());
        assert_eq!(results_buttons(), [false, false], "nothing found yet");
        start.emit_clicked();
        assert!(stop.is_sensitive());
        // Look after every main loop iteration, not after draining the loop as
        // `wait` does. One UI tick takes at most `TURN_LIMIT` results and the
        // queue holds `QUEUE_CAPACITY`, so when the first ones show, the
        // search over more files than both cannot have finished.
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while hits(&builder) == 0 {
            assert!(Instant::now() < deadline, "no search results");
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(
            stop.is_sensitive(),
            "results should stream before completion"
        );
        assert_eq!(results_buttons(), [true, true]);
        stop.emit_clicked();
        wait(|| start.is_sensitive());
        assert!(
            widget::<gtk::Label>(&builder, "status")
                .label()
                .contains("cancelled")
        );
        widget::<gtk::Editable>(&builder, "mask").set_text("*.txt");
        widget::<gtk::Editable>(&builder, "content").set_text("foo");
        widget::<adw::EntryRow>(&builder, "exclude").set_text("match.txt");
        start.emit_clicked();
        wait(|| start.is_sensitive());
        assert_eq!(hits(&builder), 0);
        widget::<adw::EntryRow>(&builder, "exclude").set_text("");
        start.emit_clicked();
        wait(|| start.is_sensitive());
        assert_eq!(hits(&builder), 1);
        if let Some(path) = std::env::var_os("LCMD_SEARCH_SCREENSHOT") {
            wait(|| widget::<gtk::Button>(&builder, "start").is_mapped());
            for _ in 0..30 {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                std::process::Command::new("import")
                    .args(["-window", "root"])
                    .arg(path)
                    .status()
                    .expect("screenshot requires ImageMagick import")
                    .success()
            );
        }
        widget::<gtk::ColumnView>(&builder, "results")
            .model()
            .and_downcast::<gtk::MultiSelection>()
            .unwrap()
            .select_item(0, true);
        widget::<gtk::Button>(&builder, "go").emit_clicked();
        wait(|| {
            parent
                .panel(Side::Left)
                .selected_entry()
                .is_some_and(|entry| entry.location == Location::local(source.join("match.txt")))
        });
        let builder = create(&parent, None);
        widget::<gtk::Editable>(&builder, "mask").set_text("*.txt");
        widget::<gtk::Editable>(&builder, "content").set_text("foo");
        let start: gtk::Button = widget(&builder, "start");
        start.emit_clicked();
        wait(|| start.is_sensitive());
        widget::<gtk::Button>(&builder, "feed").emit_clicked();
        assert!(matches!(
            parent.location(Side::Left),
            Location::Virtual { .. }
        ));
        wait(|| {
            parent
                .panel(Side::Left)
                .selected_entry()
                .is_some_and(|entry| entry.location == Location::local(source.join("match.txt")))
        });
        gio::prelude::ActionGroupExt::activate_action(&parent, "copy", None);
        parent.operations().test_submit_copy();
        wait(|| destination.join("match.txt").exists());
        wait(|| parent.operations().test_jobs_idle());
        assert_eq!(
            std::fs::read(destination.join("match.txt")).unwrap(),
            b"foo"
        );
        // The finished copy reloads the results listing; Delete needs the
        // entry under the cursor again.
        wait(|| {
            parent
                .panel(Side::Left)
                .selected_entry()
                .is_some_and(|entry| entry.location == Location::local(source.join("match.txt")))
        });
        gio::prelude::ActionGroupExt::activate_action(&parent, "delete", None);
        parent.operations().test_confirm_delete();
        wait(|| !source.join("match.txt").exists());
        wait(|| parent.panel(Side::Left).entries().is_empty());
        parent.close();
    }
}
