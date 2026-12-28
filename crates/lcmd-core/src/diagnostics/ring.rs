//! The in-memory list of the latest events (breadcrumbs).

use std::collections::VecDeque;

/// How many breadcrumbs the ring keeps.
pub const RING_CAPACITY: usize = 200;

/// What kind of event a breadcrumb records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The start of the program and of a diagnostic log.
    Info,
    /// A command that was dispatched (its id).
    Command,
    /// A window opened or closed (its type).
    Window,
    /// A dialog opened or closed (its type).
    Dialog,
    /// The keyboard focus moved between text widgets (their types).
    Focus,
    /// A job started, finished or failed (its kind).
    Job,
    /// A message of a library (`GLib`, GTK, ...) at warning level or above.
    Library,
    /// A panic of the program.
    Panic,
}

impl Kind {
    /// The short name written in front of the text of a line.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Command => "command",
            Self::Window => "window",
            Self::Dialog => "dialog",
            Self::Focus => "focus",
            Self::Job => "job",
            Self::Library => "library",
            Self::Panic => "panic",
        }
    }
}

/// One event: when (milliseconds since the program started), what kind and a
/// short text without personal data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crumb {
    pub millis: u64,
    pub kind: Kind,
    pub text: String,
}

impl Crumb {
    /// The line of the log: `+12.345s [kind] text`.
    pub fn line(&self) -> String {
        format_line(self.millis, self.kind, &self.text)
    }
}

/// `+12.345s [kind] text`: the time is relative to the start of the program,
/// so that the log of a run reads like a timeline; the header names the date.
pub fn format_line(millis: u64, kind: Kind, text: &str) -> String {
    format!(
        "+{}.{:03}s [{}] {text}",
        millis / 1000,
        millis % 1000,
        kind.tag()
    )
}

/// A ring of the latest [`RING_CAPACITY`] breadcrumbs.
#[derive(Debug)]
pub struct Ring {
    items: VecDeque<Crumb>,
    capacity: usize,
}

impl Default for Ring {
    fn default() -> Self {
        Self::with_capacity(RING_CAPACITY)
    }
}

impl Ring {
    /// An empty ring of the default size, for a `static`.
    pub(super) const fn new_const() -> Self {
        Self {
            items: VecDeque::new(),
            capacity: RING_CAPACITY,
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            items: VecDeque::with_capacity(capacity.min(RING_CAPACITY)),
            capacity: capacity.max(1),
        }
    }

    /// Adds a breadcrumb, dropping the oldest when the ring is full.
    pub fn push(&mut self, crumb: Crumb) {
        if self.items.len() == self.capacity {
            self.items.pop_front();
        }
        self.items.push_back(crumb);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The breadcrumbs, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Crumb> {
        self.items.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crumb(n: u64) -> Crumb {
        Crumb {
            millis: n,
            kind: Kind::Command,
            text: format!("c{n}"),
        }
    }

    #[test]
    fn the_ring_keeps_the_latest_items() {
        let mut ring = Ring::with_capacity(3);
        assert!(ring.is_empty());
        for n in 0..5 {
            ring.push(crumb(n));
        }
        assert_eq!(ring.len(), 3);
        let texts: Vec<_> = ring.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["c2", "c3", "c4"]);
    }

    #[test]
    fn the_default_ring_holds_two_hundred() {
        let mut ring = Ring::default();
        for n in 0..500 {
            ring.push(crumb(n));
        }
        assert_eq!(ring.len(), RING_CAPACITY);
        assert_eq!(ring.iter().next().map(|c| c.millis), Some(300));
    }

    #[test]
    fn lines_read_as_a_timeline() {
        let line = Crumb {
            millis: 12_345,
            kind: Kind::Dialog,
            text: "opened AdwAlertDialog".to_owned(),
        }
        .line();
        assert_eq!(line, "+12.345s [dialog] opened AdwAlertDialog");
        assert_eq!(format_line(7, Kind::Info, "x"), "+0.007s [info] x");
    }
}
