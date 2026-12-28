//! The hand-over of search results from the search thread to the window that
//! shows them.
//!
//! The search thread pushes results one at a time; the window takes them in
//! batches on its own schedule (a timer on the main loop), so a search that
//! finds several hundred thousand entries costs the window one list update per
//! batch instead of one per result, and the window decides how much it takes
//! per turn of its main loop. The queue holds at most `capacity` results: a
//! search that finds results faster than the window takes them waits, so the
//! memory stays bounded, and a cancelled search stops waiting at once. The lock
//! is held only to move items in or out, never while the window works on them.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::CancelToken;

/// How often a producer blocked on a full queue looks at its cancel token.
const CANCEL_POLL: Duration = Duration::from_millis(20);

#[derive(Debug)]
struct Inner<T> {
    items: VecDeque<T>,
    closed: bool,
}

/// A bounded queue of results, filled by one search thread and emptied in
/// batches by the window (see the module documentation).
#[derive(Debug)]
pub struct ResultQueue<T> {
    inner: Mutex<Inner<T>>,
    space: Condvar,
    capacity: usize,
}

impl<T> ResultQueue<T> {
    /// A queue that holds at most `capacity` (at least one) results.
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                items: VecDeque::new(),
                closed: false,
            }),
            space: Condvar::new(),
            capacity: capacity.max(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<T>> {
        // Nothing can be left half-done under the lock (it only moves items),
        // so a panic elsewhere while it was held leaves usable data.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a result, waiting while the queue is full. Returns false, without
    /// adding it, when `cancel` is cancelled or the queue was closed.
    pub fn push(&self, item: T, cancel: &CancelToken) -> bool {
        let mut inner = self.lock();
        loop {
            if inner.closed || cancel.is_cancelled() {
                return false;
            }
            if inner.items.len() < self.capacity {
                inner.items.push_back(item);
                return true;
            }
            inner = self
                .space
                .wait_timeout(inner, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Removes and returns up to `max` of the oldest results, in the order
    /// they were pushed. The work is proportional to the number taken.
    pub fn take(&self, max: usize) -> Vec<T> {
        let mut inner = self.lock();
        let count = max.min(inner.items.len());
        let batch: Vec<T> = inner.items.drain(..count).collect();
        drop(inner);
        if !batch.is_empty() {
            self.space.notify_all();
        }
        batch
    }

    /// Marks the end of the results: later pushes fail and wake up.
    pub fn close(&self) {
        self.lock().closed = true;
        self.space.notify_all();
    }

    /// Whether the queue was closed and every result was taken.
    pub fn is_finished(&self) -> bool {
        let inner = self.lock();
        inner.closed && inner.items.is_empty()
    }

    /// The number of results waiting.
    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    /// Whether no result is waiting.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    /// Many results go through in order, in batches no larger than asked
    /// for, and the queue never holds more than its capacity.
    #[test]
    fn delivers_every_result_in_order_in_bounded_batches() {
        const COUNT: usize = 300_000;
        const CAPACITY: usize = 4096;
        const BATCH: usize = 1000;
        let queue = Arc::new(ResultQueue::new(CAPACITY));
        let cancel = CancelToken::default();
        let producer = {
            let queue = queue.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                for index in 0..COUNT {
                    assert!(queue.push(index, &cancel));
                }
                queue.close();
            })
        };
        let mut received = Vec::with_capacity(COUNT);
        let started = Instant::now();
        while !queue.is_finished() {
            assert!(queue.len() <= CAPACITY);
            let batch = queue.take(BATCH);
            assert!(batch.len() <= BATCH);
            if batch.is_empty() {
                std::thread::yield_now();
            }
            received.extend(batch);
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "the hand-over stalled"
            );
        }
        producer.join().unwrap();
        assert_eq!(received.len(), COUNT);
        assert!(
            received
                .iter()
                .enumerate()
                .all(|(index, item)| index == *item)
        );
    }

    /// A batch costs work proportional to its own size, not to the results
    /// waiting behind it: taking a full queue in small batches is linear.
    #[test]
    fn taking_small_batches_from_a_full_queue_is_linear() {
        const COUNT: usize = 1_000_000;
        let queue = ResultQueue::new(COUNT);
        let cancel = CancelToken::default();
        for index in 0..COUNT {
            assert!(queue.push(index, &cancel));
        }
        let started = Instant::now();
        let mut taken = 0;
        loop {
            let batch = queue.take(16);
            if batch.is_empty() {
                break;
            }
            taken += batch.len();
        }
        assert_eq!(taken, COUNT);
        // Quadratic shifting would take minutes; linear work is milliseconds.
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A search blocked on a full queue stops waiting as soon as it is
    /// cancelled (the window closed or Stop was pressed).
    #[test]
    fn full_queue_releases_a_cancelled_producer() {
        let queue = Arc::new(ResultQueue::new(1));
        let cancel = CancelToken::default();
        assert!(queue.push(0, &cancel));
        let pushed = Arc::new(AtomicUsize::new(0));
        let producer = {
            let queue = queue.clone();
            let cancel = cancel.clone();
            let pushed = pushed.clone();
            std::thread::spawn(move || {
                let added = queue.push(1, &cancel);
                pushed.store(1, Ordering::SeqCst);
                added
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(pushed.load(Ordering::SeqCst), 0, "pushed into a full queue");
        let cancelled = Instant::now();
        cancel.cancel();
        assert!(!producer.join().unwrap());
        assert!(cancelled.elapsed() < Duration::from_secs(1));
        assert_eq!(queue.take(10), vec![0]);
    }

    /// Closing wakes a producer waiting for room, and later pushes fail.
    #[test]
    fn close_releases_a_waiting_producer() {
        let queue = Arc::new(ResultQueue::new(1));
        let cancel = CancelToken::default();
        assert!(queue.push("first", &cancel));
        let producer = {
            let queue = queue.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || queue.push("second", &cancel))
        };
        std::thread::sleep(Duration::from_millis(50));
        queue.close();
        assert!(!producer.join().unwrap());
        assert!(!queue.is_finished());
        assert_eq!(queue.take(5), vec!["first"]);
        assert!(queue.is_finished());
        assert!(!queue.push("late", &cancel));
    }
}
