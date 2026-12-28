use crate::Location;
use crate::state::ViewPos;

/// One place of the history and the view the tab had when it left it.
#[derive(Clone, Debug)]
struct Entry {
    location: Location,
    view: ViewPos,
    /// The scroll position of the folder is still to be reported
    /// ([`NavHistory::set_top`]).
    awaiting_top: bool,
}

impl Entry {
    fn new(location: Location, view: ViewPos, awaiting_top: bool) -> Self {
        Self {
            location,
            view,
            awaiting_top,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NavHistory {
    back: Vec<Entry>,
    forward: Vec<Entry>,
    limit: usize,
}

impl Default for NavHistory {
    fn default() -> Self {
        Self::with_limit(50)
    }
}

impl NavHistory {
    pub fn with_limit(limit: usize) -> Self {
        Self {
            back: Vec::new(),
            forward: Vec::new(),
            limit,
        }
    }

    /// The tab leaves `location` for a new place; `view` is what it showed.
    pub fn push(&mut self, location: Location, view: ViewPos) {
        if self.limit == 0 {
            return;
        }
        self.clear_awaiting();
        self.back.push(Entry::new(location, view, true));
        if self.back.len() > self.limit {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    /// Steps back from `current` (shown with `view`); returns the place and the
    /// view the tab had when it left it.
    pub fn back(&mut self, current: &Location, view: ViewPos) -> Option<(Location, ViewPos)> {
        self.back_step(current, view, true)
    }

    /// Steps forward from `current` (shown with `view`).
    pub fn forward(&mut self, current: &Location, view: ViewPos) -> Option<(Location, ViewPos)> {
        self.forward_step(current, view, true)
    }

    /// Like [`Self::back`]; `reported` is false for the places a multi-step
    /// jump only passes through (their scroll position is never reported).
    pub fn back_step(
        &mut self,
        current: &Location,
        view: ViewPos,
        reported: bool,
    ) -> Option<(Location, ViewPos)> {
        let destination = self.back.pop()?;
        self.push_forward(Entry::new(current.clone(), view, reported));
        Some((destination.location, destination.view))
    }

    /// Like [`Self::forward`]; see [`Self::back_step`].
    pub fn forward_step(
        &mut self,
        current: &Location,
        view: ViewPos,
        reported: bool,
    ) -> Option<(Location, ViewPos)> {
        let destination = self.forward.pop()?;
        self.push_back(Entry::new(current.clone(), view, reported));
        Some((destination.location, destination.view))
    }

    /// The scroll position of `location`, which the tab left last, arrives:
    /// it goes into the entry made for it.
    pub fn set_top(
        &mut self,
        location: &Location,
        top_key: Option<crate::EntryKey>,
        top_index: usize,
    ) {
        for entry in self.back.iter_mut().chain(self.forward.iter_mut()) {
            if entry.awaiting_top && entry.location == *location {
                entry.awaiting_top = false;
                entry.view.top_key = top_key;
                entry.view.top_index = Some(top_index);
                return;
            }
        }
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn back_entries(&self) -> impl DoubleEndedIterator<Item = &Location> {
        self.back.iter().map(|entry| &entry.location)
    }

    pub fn forward_entries(&self) -> impl DoubleEndedIterator<Item = &Location> {
        self.forward.iter().map(|entry| &entry.location)
    }

    pub fn from_entries(back: Vec<Location>, forward: Vec<Location>) -> Self {
        let mut history = Self::default();
        let plain = |location| Entry::new(location, ViewPos::default(), false);
        history.back = back
            .into_iter()
            .rev()
            .take(history.limit)
            .map(plain)
            .collect();
        history.back.reverse();
        history.forward = forward
            .into_iter()
            .rev()
            .take(history.limit)
            .map(plain)
            .collect();
        history.forward.reverse();
        history
    }

    fn clear_awaiting(&mut self) {
        for entry in self.back.iter_mut().chain(self.forward.iter_mut()) {
            entry.awaiting_top = false;
        }
    }

    fn push_back(&mut self, entry: Entry) {
        if self.limit == 0 {
            return;
        }
        if entry.awaiting_top {
            self.clear_awaiting();
        }
        self.back.push(entry);
        if self.back.len() > self.limit {
            self.back.remove(0);
        }
    }

    fn push_forward(&mut self, entry: Entry) {
        if self.limit == 0 {
            return;
        }
        if entry.awaiting_top {
            self.clear_awaiting();
        }
        self.forward.push(entry);
        if self.forward.len() > self.limit {
            self.forward.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_limits_and_forward_is_truncated_after_new_navigation() {
        let mut history = NavHistory::with_limit(2);
        let a = Location::local("/a");
        let b = Location::local("/b");
        let c = Location::local("/c");
        history.push(a.clone(), ViewPos::default());
        history.push(b.clone(), ViewPos::default());
        history.push(c.clone(), ViewPos::default());
        assert_eq!(
            history
                .back(&Location::local("/d"), ViewPos::default())
                .map(|e| e.0),
            Some(c)
        );
        assert_eq!(
            history
                .back(&Location::local("/c"), ViewPos::default())
                .map(|e| e.0),
            Some(b)
        );
        assert_eq!(
            history.back(&Location::local("/b"), ViewPos::default()),
            None
        );
        history.push(Location::local("/new"), ViewPos::default());
        assert!(!history.can_go_forward());
    }
}
