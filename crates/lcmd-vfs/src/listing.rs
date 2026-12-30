//! For a backend whose worker reads a folder while the caller of
//! [`crate::Vfs::read_dir`] takes the entries: they are handed on as they
//! arrive, in batches.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::{CancelToken, Entry, VfsError};

/// The most entries of a batch.
pub const BATCH: usize = 256;
/// How long the entries of a batch that is not full are held back.
const HOLD: Duration = Duration::from_millis(200);
/// How often the cancellation is looked at while nothing arrives.
const POLL: Duration = Duration::from_millis(50);

/// What the worker sends.
#[derive(Debug)]
pub enum Part {
    Entries(Vec<Entry>),
    /// The end of the listing; an error says that it is not complete.
    Done(Result<(), VfsError>),
}

/// Gives the entries the worker sends to `sink`: the first ones at once, the
/// later ones in full batches or after a moment. Ends with what the worker
/// says at the end, or with [`VfsError::Cancelled`] when `cancel` is cancelled
/// or `give_up` says so. `None`: the worker ended without a word.
///
/// What is still held back when the listing fails is left out: it is not
/// complete anyway.
pub fn receive(
    parts: &Receiver<Part>,
    cancel: &CancelToken,
    sink: &mut dyn FnMut(Vec<Entry>),
    mut give_up: impl FnMut() -> bool,
) -> Option<Result<(), VfsError>> {
    let mut held: Vec<Entry> = Vec::new();
    let mut given: Option<Instant> = None;
    let mut end = None;
    loop {
        if cancel.is_cancelled() {
            return Some(Err(VfsError::Cancelled));
        }
        if matches!(end, Some(Err(_))) {
            return end;
        }
        let due = end.is_some() || given.is_none_or(|at| at.elapsed() >= HOLD);
        if held.len() >= BATCH || (due && !held.is_empty()) {
            let rest = held.split_off(held.len().min(BATCH));
            let batch = std::mem::replace(&mut held, rest);
            cancel.add_progress(batch.len() as u64);
            sink(batch);
            // What is left after a full batch is not held back any longer
            // than it was.
            if held.is_empty() || given.is_none() {
                given = Some(Instant::now());
            }
            // The sink may have cancelled.
            if cancel.is_cancelled() {
                return Some(Err(VfsError::Cancelled));
            }
            continue;
        }
        if end.is_some() {
            return end;
        }
        match parts.recv_timeout(POLL) {
            Ok(Part::Entries(mut entries)) => held.append(&mut entries),
            Ok(Part::Done(result)) => end = Some(result),
            Err(RecvTimeoutError::Timeout) => {
                if give_up() {
                    return Some(Err(VfsError::Cancelled));
                }
            }
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::{EntryKind, Location};

    fn entries(count: usize) -> Vec<Entry> {
        (0..count)
            .map(|index| Entry {
                name: index.to_string().into(),
                location: Location::local("/x"),
                kind: EntryKind::File,
                size: None,
                modified: None,
                created: None,
                attrs: crate::Attrs::default(),
                content_type: None,
                extra: crate::Properties::default(),
            })
            .collect()
    }

    #[test]
    fn batches_are_bounded_and_complete() {
        let (sender, receiver) = mpsc::channel();
        sender.send(Part::Entries(entries(3))).unwrap();
        sender.send(Part::Entries(entries(1000))).unwrap();
        sender.send(Part::Done(Ok(()))).unwrap();
        let mut sizes = Vec::new();
        let result = receive(
            &receiver,
            &CancelToken::default(),
            &mut |batch| sizes.push(batch.len()),
            || false,
        );
        assert!(matches!(result, Some(Ok(()))));
        assert_eq!(sizes.first(), Some(&3));
        assert!(sizes.iter().all(|size| *size <= BATCH));
        assert_eq!(sizes.iter().sum::<usize>(), 1003);
    }

    #[test]
    fn few_entries_are_not_held_until_the_end() {
        let (sender, receiver) = mpsc::channel();
        sender.send(Part::Entries(entries(1))).unwrap();
        let mut sizes = Vec::new();
        let result = receive(
            &receiver,
            &CancelToken::default(),
            &mut |batch| {
                sizes.push(batch.len());
                match sizes.len() {
                    1 => sender.send(Part::Entries(entries(2))).unwrap(),
                    _ => sender.send(Part::Done(Err(VfsError::Unsupported))).unwrap(),
                }
            },
            || false,
        );
        assert!(matches!(result, Some(Err(VfsError::Unsupported))));
        assert_eq!(sizes, [1, 2]);
    }

    #[test]
    fn a_sink_that_cancels_ends_the_listing() {
        let (sender, receiver) = mpsc::channel();
        sender.send(Part::Entries(entries(600))).unwrap();
        let cancel = CancelToken::default();
        let mut batches = 0;
        let result = receive(
            &receiver,
            &cancel,
            &mut |_| {
                batches += 1;
                cancel.cancel();
            },
            || false,
        );
        assert!(matches!(result, Some(Err(VfsError::Cancelled))));
        assert_eq!(batches, 1);
    }
}
