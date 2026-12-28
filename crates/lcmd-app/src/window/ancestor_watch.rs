//! Notices a folder above a shown folder being renamed or moved (Linux): the
//! folder's own watcher says nothing then. One inotify instance, shared by all
//! tabs and asking only for moves, so it costs nothing while nothing moves.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, TryLockError};

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask, Watches};

type Callback = Arc<dyn Fn() + Send + Sync>;

struct Hub {
    watches: Watches,
    /// Who wants to hear of each watched folder.
    listeners: HashMap<WatchDescriptor, Vec<(u64, Callback)>>,
}

static HUB: OnceLock<Option<Arc<Mutex<Hub>>>> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(0);

fn hub() -> Option<Arc<Mutex<Hub>>> {
    HUB.get_or_init(|| {
        let inotify = Inotify::init()
            .inspect_err(|error| eprintln!("Could not watch for moved folders: {error}"))
            .ok()?;
        let hub = Arc::new(Mutex::new(Hub {
            watches: inotify.watches(),
            listeners: HashMap::new(),
        }));
        let reader = hub.clone();
        std::thread::spawn(move || read(inotify, &reader));
        Some(hub)
    })
    .clone()
}

fn read(mut inotify: Inotify, hub: &Mutex<Hub>) {
    let mut buffer = [0; 4096];
    loop {
        let events = match inotify.read_events_blocking(&mut buffer) {
            Ok(events) => events,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                eprintln!("Could not watch for moved folders: {error}");
                return;
            }
        };
        let mut told: Vec<Callback> = Vec::new();
        {
            let mut hub = hub.lock().unwrap_or_else(PoisonError::into_inner);
            for event in events {
                if event.mask.contains(EventMask::Q_OVERFLOW) {
                    // What was lost is not known: everyone looks.
                    told.extend(
                        hub.listeners
                            .values()
                            .flatten()
                            .map(|(_, call)| call.clone()),
                    );
                } else if event.mask.contains(EventMask::IGNORED) {
                    hub.listeners.remove(&event.wd);
                } else if let Some(listeners) = hub.listeners.get(&event.wd) {
                    told.extend(listeners.iter().map(|(_, call)| call.clone()));
                }
            }
        }
        for call in told {
            call();
        }
    }
}

/// Calls back when one of the folders it was made for is renamed or moved,
/// until it is dropped.
pub(super) struct AncestorWatch {
    id: u64,
    folders: Vec<WatchDescriptor>,
}

impl AncestorWatch {
    /// Watches `folders` (those that cannot be watched are left out). Asks the
    /// file system, so not for the main thread.
    pub(super) fn new(folders: &[&Path], call: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        if folders.is_empty() {
            return None;
        }
        let hub = hub()?;
        let call: Callback = Arc::new(call);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut hub = hub.lock().unwrap_or_else(PoisonError::into_inner);
        let folders = folders
            .iter()
            .filter_map(|folder| {
                let watched = hub.watches.add(folder, WatchMask::MOVE_SELF).ok()?;
                hub.listeners
                    .entry(watched.clone())
                    .or_default()
                    .push((id, call.clone()));
                Some(watched)
            })
            .collect();
        Some(Self { id, folders })
    }
}

fn forget(hub: &mut Hub, id: u64, folders: Vec<WatchDescriptor>) {
    for folder in folders {
        let Some(listeners) = hub.listeners.get_mut(&folder) else {
            continue;
        };
        listeners.retain(|(other, _)| *other != id);
        if listeners.is_empty() {
            hub.listeners.remove(&folder);
            // Fails only for a folder that is gone meanwhile.
            let _ = hub.watches.remove(folder);
        }
    }
}

impl Drop for AncestorWatch {
    fn drop(&mut self) {
        let Some(hub) = hub() else { return };
        let (id, folders) = (self.id, std::mem::take(&mut self.folders));
        // A watch being added may wait for its disk: never on this thread.
        match hub.try_lock() {
            Ok(mut hub) => forget(&mut hub, id, folders),
            Err(TryLockError::Poisoned(hub)) => forget(&mut hub.into_inner(), id, folders),
            Err(TryLockError::WouldBlock) => {
                let hub = hub.clone();
                std::thread::spawn(move || {
                    let mut hub = hub.lock().unwrap_or_else(PoisonError::into_inner);
                    forget(&mut hub, id, folders);
                });
            }
        }
    }
}
