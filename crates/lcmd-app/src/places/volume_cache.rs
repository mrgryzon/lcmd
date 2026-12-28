//! The Windows drives for Places, read off the main thread.
//!
//! Listing drives asks Windows about each of them (label, file system), and a
//! network drive whose server is gone takes seconds to answer, a card reader
//! or an optical drive may spin up first. Nothing of that may run while the
//! Places popup opens, so the list is kept here: readers get the last one at
//! once and a refresh runs on a helper thread (one at a time, when the last
//! is older than [`REFRESH_AFTER`]). The first read after the start finds
//! nothing yet unless [`warm`] ran at startup; the popup then fills in when
//! the helper is done.

// Only Windows lists its drives this way (the tests do, on every platform).
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lcmd_core::{BasicPlatform, PlatformServices, Volume};

/// How old the list may get before a read starts a new refresh.
const REFRESH_AFTER: Duration = Duration::from_millis(1000);

#[derive(Default)]
struct State {
    volumes: Option<Vec<Volume>>,
    loading: bool,
    loaded_at: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State {
    volumes: None,
    loading: false,
    loaded_at: None,
});

#[cfg(test)]
type Loader = std::sync::Arc<dyn Fn() -> Vec<Volume> + Send + Sync>;

/// Test hook: lists these volumes instead of the system's (used on every
/// platform while set).
#[cfg(test)]
static TEST_LOADER: Mutex<Option<Loader>> = Mutex::new(None);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn load() -> Vec<Volume> {
    #[cfg(test)]
    {
        let loader = TEST_LOADER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(loader) = loader {
            return loader();
        }
    }
    BasicPlatform.volumes().unwrap_or_default()
}

/// Whether the test hook replaces the system's drives.
#[cfg(test)]
pub(crate) fn overridden() -> bool {
    TEST_LOADER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

/// Makes the next reads list `loader`'s volumes, forgetting the old list.
#[cfg(test)]
pub(crate) fn set_test_loader(loader: Option<Loader>) {
    *TEST_LOADER.lock().unwrap_or_else(PoisonError::into_inner) = loader;
    *state() = State::default();
}

fn start_refresh() {
    {
        let mut state = state();
        if state.loading {
            return;
        }
        state.loading = true;
    }
    let spawned = std::thread::Builder::new()
        .name("lcmd-drives".to_owned())
        .spawn(|| {
            let volumes = load();
            let mut state = state();
            state.volumes = Some(volumes);
            state.loaded_at = Some(Instant::now());
            state.loading = false;
        });
    if spawned.is_err() {
        state().loading = false;
    }
}

/// Starts reading the drives so the first Places popup has them.
pub(crate) fn warm() {
    start_refresh();
}

/// The drives as last read (`None` before the first read has finished); never
/// waits. Starts a refresh when the list is old.
pub(crate) fn volumes() -> Option<Vec<Volume>> {
    let (volumes, stale) = {
        let state = state();
        (
            state.volumes.clone(),
            state
                .loaded_at
                .is_none_or(|at| at.elapsed() >= REFRESH_AFTER),
        )
    };
    if stale {
        start_refresh();
    }
    volumes
}

/// Whether a refresh is running.
pub(crate) fn loading() -> bool {
    state().loading
}
