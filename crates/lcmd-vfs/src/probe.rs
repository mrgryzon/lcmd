//! Probes of devices that may take very long to answer (an unreachable
//! network drive), run on helper threads so the caller waits a bounded time.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The number of results after which old ones are dropped.
const PRUNE_AT: usize = 256;

enum Slot<V> {
    Running { since: Instant },
    Done { value: V, at: Instant },
}

struct Shared<K, V> {
    slots: Mutex<HashMap<K, Slot<V>>>,
    finished: Condvar,
}

/// Results of probes by key. A probe runs on its own thread; [`ProbeCache::get`]
/// waits for it only up to a limit counted from the probe's start, so a probe
/// that hangs for half a minute costs the caller that limit once, not on every
/// call, and is never started twice while it runs. A finished result is
/// reused while it is fresh.
pub struct ProbeCache<K, V> {
    shared: Arc<Shared<K, V>>,
    fresh: Duration,
}

impl<K, V> ProbeCache<K, V>
where
    K: Hash + Eq + Clone + Send + 'static,
    V: Clone + Send + 'static,
{
    /// A cache whose results stay valid for `fresh`.
    #[must_use]
    pub fn new(fresh: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                slots: Mutex::new(HashMap::new()),
                finished: Condvar::new(),
            }),
            fresh,
        }
    }

    /// Drops results that are no longer fresh once there are many, so a cache
    /// keyed by path does not grow for as long as the program runs.
    fn prune(&self, slots: &mut HashMap<K, Slot<V>>) {
        if slots.len() >= PRUNE_AT {
            slots.retain(|_, slot| match slot {
                Slot::Running { .. } => true,
                Slot::Done { at, .. } => at.elapsed() < self.fresh,
            });
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<K, Slot<V>>> {
        self.shared
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The result of `probe` for `key`: a fresh earlier result, or the one of
    /// a probe started now (or still running) if it finishes within `wait` of
    /// its start. `None` when it has not finished by then (or no thread could
    /// be started); the probe goes on and a later call finds its result.
    pub fn get(
        &self,
        key: &K,
        wait: Duration,
        probe: impl FnOnce() -> V + Send + 'static,
    ) -> Option<V> {
        let mut probe = Some(probe);
        // Set once this call has started a probe: its result is as fresh as it gets.
        let mut started = false;
        let mut slots = self.lock();
        loop {
            match slots.get(key) {
                Some(Slot::Done { value, at }) if started || at.elapsed() < self.fresh => {
                    return Some(value.clone());
                }
                Some(Slot::Running { since }) => {
                    let remaining = wait.saturating_sub(since.elapsed());
                    if remaining.is_zero() {
                        return None;
                    }
                    slots = self
                        .shared
                        .finished
                        .wait_timeout(slots, remaining)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                _ => {
                    let probe = probe.take()?;
                    started = true;
                    self.prune(&mut slots);
                    slots.insert(
                        key.clone(),
                        Slot::Running {
                            since: Instant::now(),
                        },
                    );
                    let shared = Arc::clone(&self.shared);
                    let owned = key.clone();
                    let spawned = std::thread::Builder::new()
                        .name("lcmd-probe".to_owned())
                        .spawn(move || {
                            let value = probe();
                            shared
                                .slots
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(
                                    owned,
                                    Slot::Done {
                                        value,
                                        at: Instant::now(),
                                    },
                                );
                            shared.finished.notify_all();
                        });
                    if spawned.is_err() {
                        slots.remove(key);
                        return None;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_quick_probe_answers_and_is_reused_while_fresh() {
        let cache = ProbeCache::new(Duration::from_secs(60));
        let runs = Arc::new(AtomicUsize::new(0));
        for _ in 0..3 {
            let runs = Arc::clone(&runs);
            let value = cache.get(&'Z', Duration::from_secs(5), move || {
                runs.fetch_add(1, Ordering::SeqCst);
                7
            });
            assert_eq!(value, Some(7));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_slow_probe_gives_up_at_the_limit_and_answers_later() {
        let cache = ProbeCache::new(Duration::from_secs(60));
        let runs = Arc::new(AtomicUsize::new(0));
        let started = Instant::now();
        let first = {
            let runs = Arc::clone(&runs);
            cache.get(&1, Duration::from_millis(50), move || {
                runs.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(400));
                "late"
            })
        };
        assert_eq!(first, None);
        assert!(started.elapsed() < Duration::from_millis(300));
        // While it runs, a second caller neither waits for long nor starts another.
        let again = Instant::now();
        let second = cache.get(&1, Duration::from_millis(50), || "other");
        assert_eq!(second, None);
        assert!(again.elapsed() < Duration::from_millis(100));
        // Once it has finished its result is there.
        let third = cache.get(&1, Duration::from_secs(5), || "other");
        assert_eq!(third, Some("late"));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_stale_result_is_probed_again() {
        let cache = ProbeCache::new(Duration::ZERO);
        assert_eq!(cache.get(&1, Duration::from_secs(5), || 1), Some(1));
        assert_eq!(cache.get(&1, Duration::from_secs(5), || 2), Some(2));
    }

    #[test]
    fn keys_are_probed_independently() {
        let cache = ProbeCache::new(Duration::from_secs(60));
        assert_eq!(
            cache.get(&'A', Duration::from_millis(20), || {
                std::thread::sleep(Duration::from_millis(300));
                1
            }),
            None
        );
        assert_eq!(cache.get(&'B', Duration::from_secs(5), || 2), Some(2));
    }

    #[test]
    fn old_results_are_dropped_when_there_are_many() {
        let cache = ProbeCache::new(Duration::ZERO);
        for key in 0..=PRUNE_AT {
            assert_eq!(cache.get(&key, Duration::from_secs(5), || ()), Some(()));
        }
        assert!(cache.lock().len() <= 1);
    }
}
