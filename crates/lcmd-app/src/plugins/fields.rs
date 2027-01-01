//! The fields of metadata plugins and of e-mail messages: the one store of their values, which the
//! scripts of the app read, the reader that fills it, and what waits for it.
//! Nothing here blocks: a plugin is read on threads of the reader, and the
//! main loop looks now and then while something is waited for.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use lcmd_core::plugin_fields::{FieldInfo, FieldReader, FieldRequest, FieldStore, FieldValue};
use lcmd_core::plugins::PluginHost;
use lcmd_core::{CustomColumn, Entry, VfsRegistry};

/// How often what is waited for is looked at.
const TICK: Duration = Duration::from_millis(40);

static STORE: LazyLock<Arc<FieldStore>> =
    LazyLock::new(|| Arc::new(FieldStore::new(Some(Arc::new(lcmd_gio::guess_mime_type)))));

/// Run once, with the first failure.
type Done = Box<dyn FnOnce(Option<Arc<str>>)>;

struct Waiter {
    id: u64,
    requests: Vec<FieldRequest>,
    done: Done,
}

thread_local! {
    /// Made at once, as messages need no plugin; making it does nothing.
    static READER: FieldReader = FieldReader::built_in(Arc::clone(&STORE));
    static WAITERS: RefCell<Vec<Waiter>> = const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(0) };
    static TICKING: Cell<bool> = const { Cell::new(false) };
    /// The plugins whose failure to read was said already.
    static TOLD: RefCell<BTreeSet<Arc<str>>> = const { RefCell::new(BTreeSet::new()) };
}

/// The providers that are on and what was read.
pub(crate) fn store() -> &'static Arc<FieldStore> {
    &STORE
}

/// Gives the reader the plugins of `host` that are on. Starts none.
pub(super) fn start(host: Arc<PluginHost>, on: &BTreeSet<String>) {
    READER.with(|reader| {
        reader.set_host(host);
        reader.set_enabled(on);
    });
}

/// What the reader reads messages from: the registry of the windows.
pub(crate) fn set_files(files: Arc<VfsRegistry>) {
    READER.with(|reader| reader.set_files(files));
}

pub(super) fn set_enabled(on: &BTreeSet<String>) {
    TOLD.with_borrow_mut(BTreeSet::clear);
    READER.with(|reader| reader.set_enabled(on));
}

#[cfg(test)]
thread_local! {
    /// How long [`request`] waits before it asks, for tests of what is read
    /// meanwhile.
    pub(crate) static REQUEST_DELAY: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Asks for the fields `keys` of a file; `None` when nothing is to be waited
/// for.
pub(crate) fn request(entry: &Arc<Entry>, keys: &[String], urgent: bool) -> Option<FieldRequest> {
    if keys.is_empty() {
        return None;
    }
    #[cfg(test)]
    std::thread::sleep(REQUEST_DELAY.get());
    READER.with(|reader| reader.request(entry, keys, urgent))
}

/// Something that waits for requests. Dropping it gives them up.
pub(crate) struct Waiting(u64);

impl Drop for Waiting {
    fn drop(&mut self) {
        let waiter = WAITERS
            .try_with(|waiters| {
                let mut waiters = waiters.borrow_mut();
                let at = waiters.iter().position(|waiter| waiter.id == self.0)?;
                Some(waiters.swap_remove(at))
            })
            .ok()
            .flatten();
        // Dropped outside the borrow.
        drop(waiter);
    }
}

/// Runs `done` on the main loop once all of `requests` are answered, unless the
/// result is dropped before.
pub(crate) fn when_done(
    requests: Vec<FieldRequest>,
    done: impl FnOnce(Option<Arc<str>>) + 'static,
) -> Waiting {
    let id = NEXT.get() + 1;
    NEXT.set(id);
    WAITERS.with_borrow_mut(|waiters| {
        waiters.push(Waiter {
            id,
            requests,
            done: Box::new(done),
        });
    });
    if !TICKING.replace(true) {
        glib::timeout_add_local(TICK, tick);
    }
    Waiting(id)
}

fn tick() -> glib::ControlFlow {
    // One at a time, as each may add or drop others.
    let ready: Vec<u64> = WAITERS.with_borrow(|waiters| {
        waiters
            .iter()
            .filter(|waiter| waiter.requests.iter().all(FieldRequest::is_done))
            .map(|waiter| waiter.id)
            .collect()
    });
    for id in ready {
        let waiter = WAITERS.with_borrow_mut(|waiters| {
            let at = waiters.iter().position(|waiter| waiter.id == id)?;
            Some(waiters.swap_remove(at))
        });
        if let Some(waiter) = waiter {
            let error = waiter.requests.iter().find_map(FieldRequest::error);
            (waiter.done)(error);
        }
    }
    if WAITERS.with_borrow(Vec::is_empty) {
        TICKING.set(false);
        glib::ControlFlow::Break
    } else {
        glib::ControlFlow::Continue
    }
}

/// Whether `error` (which names its plugin) has not been told yet.
pub(crate) fn first_of_its_kind(error: &Arc<str>) -> bool {
    TOLD.with_borrow_mut(|told| told.insert(Arc::clone(error)))
}

/// `value` as `field` is written in cells and rows.
pub(crate) fn text(field: &FieldInfo, value: &FieldValue) -> String {
    value.display(
        field.unit.as_deref(),
        crate::appearance::size_format::format,
        |time| crate::appearance::date_format::format_system_time(time).unwrap_or_default(),
    )
}

/// The cell of a custom column: a column of one field of a plugin is written
/// as the field's type says, any other one by its template.
pub(crate) fn cell(column: &CustomColumn, entry: &Arc<Entry>) -> String {
    let store = store();
    match column.plugin_field() {
        Some(key) => store
            .field(key)
            .and_then(|field| Some(text(&field, &store.value(entry, key)?)))
            .unwrap_or_default(),
        None => column.render(entry),
    }
}
