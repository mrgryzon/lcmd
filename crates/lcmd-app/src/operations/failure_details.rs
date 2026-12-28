//! What a failed or incomplete job says: a short reason for its toast (names,
//! not full paths) and the dialog behind the toast's "Details" button that
//! lists every failed and skipped item with its full path and reason.

use std::cell::Cell;
use std::fmt::Write as _;
use std::rc::Rc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::fileops::failure_text::without_stop;
use lcmd_core::jobs::{FailureText, JobError};
use lcmd_core::{LeftOutLinks, Location, Outcome};
use libadwaita as adw;

use crate::i18n::{Fill, gettext, ngettext, pgettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// How many items the dialog shows; Copy gives all of them.
pub(super) const ITEMS_SHOWN: usize = 1000;

/// The longest name a toast quotes, in characters: a longer one would push the
/// rest of the message out of sight.
const NAME_CHARS: usize = 40;

/// How many reports "Show last problems" keeps, and how many items of each:
/// what bounds the memory they hold.
pub(super) const KEPT_REPORTS: usize = 5;
pub(super) const KEPT_ITEMS: usize = 20_000;

/// `name`, with its middle left out when it has more than `limit` characters.
pub(super) fn short_name(name: &str, limit: usize) -> String {
    let count = name.chars().count();
    if count <= limit {
        return name.to_owned();
    }
    let head: String = name.chars().take(limit / 2).collect();
    let tail: String = name.chars().skip(count - limit / 2 + 1).collect();
    format!("{head}\u{2026}{tail}")
}

/// The last component of an item's path (of the member, for an item inside an
/// archive).
pub(super) fn full_item_name(location: &Location) -> String {
    if let Some(name) = lcmd_core::trash::short_name(location) {
        return name;
    }
    let name = match location {
        Location::Local(path) => path.file_name().map(|name| name.to_string_lossy()),
        Location::Archive { inner, .. } => inner.0.file_name().map(|name| name.to_string_lossy()),
        Location::Remote { uri } => uri
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .map(|name| lcmd_core::location::percent_decode(name).into()),
        Location::Virtual { .. } => None,
    };
    name.map_or_else(|| location.to_string(), std::borrow::Cow::into_owned)
}

/// The name a completion message shows for an item.
pub(super) fn item_name(location: &Location) -> String {
    short_name(&full_item_name(location), NAME_CHARS)
}

/// Whether a path starts at the beginning of `text`: an absolute path, a
/// Windows path or a URI.
fn starts_path(text: &str) -> bool {
    let mut chars = text.chars();
    let (first, second, third) = (chars.next(), chars.next(), chars.next());
    match first {
        Some('/') => second.is_some_and(|c| c != ' '),
        Some('\\') => second == Some('\\'),
        Some(c) if c.is_ascii_alphabetic() => {
            (second == Some(':') && matches!(third, Some('\\' | '/')))
                || text.split_once("://").is_some_and(|(scheme, _)| {
                    scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                })
        }
        _ => false,
    }
}

/// `message` with every path in it cut down to its last component.
pub(super) fn without_folders(message: &str) -> String {
    let mut result = String::new();
    let mut rest = message;
    let mut boundary = true;
    while let Some(next) = rest.chars().next() {
        if boundary && starts_path(rest) {
            // A path runs to the reason after it, the next path or a quote.
            let end = [": ", " /", "\u{201d}", "\"", "\n"]
                .iter()
                .filter_map(|stop| rest.find(stop))
                .min()
                .unwrap_or(rest.len());
            let path = &rest[..end];
            let windows = !path.starts_with('/') && !path.contains("://");
            let separator = |c: char| c == '/' || (windows && c == '\\');
            let trimmed = path.trim_end_matches(separator);
            match trimmed.rfind(separator) {
                Some(at) => result.push_str(&short_name(&trimmed[at + 1..], NAME_CHARS)),
                None => result.push_str(path),
            }
            rest = &rest[end..];
            boundary = false;
        } else {
            result.push(next);
            rest = &rest[next.len_utf8()..];
            boundary = matches!(next, ' ' | '\u{201c}' | '"' | '\'' | '(');
        }
    }
    result
}

/// An error message as one line of a toast.
pub(super) fn short_reason(message: &str) -> String {
    without_folders(message).replace('\n', " ")
}

/// What `failure` says first, to be continued: a sentence without its full stop.
pub(super) fn ended(failure: &FailureText) -> &str {
    if failure.technical().is_some() {
        without_stop(failure.plain())
    } else {
        failure
    }
}

/// The failure of a whole job as one line of a toast.
pub(super) fn short_failure(failure: &FailureText) -> String {
    short_reason(ended(failure))
}

/// The reason a toast gives for one failed item: it names the item.
pub(super) fn item_reason(error: &JobError) -> String {
    let location = error.location.to_string();
    let name = item_name(&error.location);
    let said = ended(&error.message);
    // The item's own path is known exactly, whatever characters it has.
    let message = match said.find(&location) {
        Some(at)
            if location.contains(['/', '\\'])
                && said[at + location.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| matches!(c, ':' | ' ' | '"' | '\u{201d}' | '\n')) =>
        {
            said.replacen(&location, &name, 1)
        }
        _ => said.to_owned(),
    };
    let reason = short_reason(&message);
    if reason.contains(&name) {
        reason
    } else {
        // Translators: part of a toast after a failed job; {reason} is why an item failed, {name} the item's name.
        gettext("{reason} ({name})").fill(&[("reason", &reason), ("name", &name)])
    }
}

/// The reason shown under an item in the list: the plain sentence, if there is
/// one, and then the technical text, without the item's own path at the end
/// (of its first line), which is already above it.
fn listed_reason(error: &JobError) -> String {
    let text: &str = &error.message;
    let (first, rest) = text.split_at(text.find('\n').unwrap_or(text.len()));
    let own = format!(": {}", error.location);
    let text = format!("{}{rest}", first.strip_suffix(&own).unwrap_or(first));
    with_sentence(&error.message, &text)
}

/// The plain sentence of `failure`, if there is one, above its technical `text`.
fn with_sentence(failure: &FailureText, text: &str) -> String {
    if failure.technical().is_some() {
        format!("{}\n{text}", failure.plain())
    } else {
        text.to_owned()
    }
}

/// The full path of a listed item. The address of an item of the trash says
/// nothing to anyone: it is named instead.
fn listed_place(location: &Location) -> String {
    if lcmd_core::trash::is_trash(location) {
        // Translators: an item of the trash in the list of a job's problems; {name} is its name.
        gettext("Trash: {name}").fill(&[("name", &full_item_name(location))])
    } else {
        location.to_string()
    }
}

/// What the details dialog of one job lists.
pub(super) struct Failure {
    /// "Copy failed" or "Copy incomplete".
    heading: String,
    /// The error of a job that failed as a whole.
    error: Option<String>,
    errors: Vec<JobError>,
    skipped: Vec<Location>,
    /// Links that lead outside the destination; only the first are kept.
    links: LeftOutLinks,
    /// How many failed and skipped items a kept report no longer holds.
    more_errors: u64,
    more_skipped: u64,
    /// The report of a batch: each of its archives with problems, by name.
    /// Such a report has no items of its own.
    sections: Vec<(String, Failure)>,
    /// The counts line of a report of a batch.
    counts: Option<String>,
}

/// One part of the list, on screen and in the copied text.
enum Block {
    /// The name of an archive of a batch, above what happened to it.
    Name(String),
    /// The error of a job that failed as a whole.
    Text(String),
    /// The full path of an item and why.
    Item(String, String),
    /// How many items are left out.
    More(String),
}

impl Failure {
    /// The report of `outcome` of the job called `title`; None when nothing
    /// failed or was skipped.
    pub(super) fn of(title: &str, outcome: &Outcome) -> Option<Self> {
        match outcome {
            Outcome::Failed(error) => Some(Self {
                // Translators: heading of the dialog with the details of a failed job; {title} is its name such as "Copy".
                heading: gettext("{title} failed").fill(&[("title", &title)]),
                error: Some(with_sentence(error, error)),
                errors: Vec::new(),
                skipped: Vec::new(),
                links: LeftOutLinks::default(),
                more_errors: 0,
                more_skipped: 0,
                sections: Vec::new(),
                counts: None,
            }),
            Outcome::Partial {
                errors,
                skipped,
                links,
            } => Some(Self {
                // Translators: heading of the dialog with the details of a job that did not finish everything; {title} is its name such as "Copy".
                heading: gettext("{title} incomplete").fill(&[("title", &title)]),
                error: None,
                errors: errors.clone(),
                skipped: skipped.clone(),
                links: links.clone(),
                more_errors: 0,
                more_skipped: 0,
                sections: Vec::new(),
                counts: None,
            }),
            Outcome::Ok | Outcome::NoMatches | Outcome::Cancelled => None,
        }
    }

    /// The same report under another heading.
    pub(super) fn headed(mut self, heading: String) -> Self {
        self.heading = heading;
        self
    }

    /// The report of a batch: `sections` are its archives with problems, each
    /// by name, and `counts` the line that sums it up.
    pub(super) fn batch(heading: String, counts: String, sections: Vec<(String, Self)>) -> Self {
        Self {
            heading,
            error: None,
            errors: Vec::new(),
            skipped: Vec::new(),
            links: LeftOutLinks::default(),
            more_errors: 0,
            more_skipped: 0,
            sections,
            counts: Some(counts),
        }
    }

    /// The list `items` under `counts`.
    pub(super) fn listed(heading: String, counts: String, items: Vec<JobError>) -> Self {
        Self {
            errors: items,
            ..Self::batch(heading, counts, Vec::new())
        }
    }

    /// A report that says only `text`, such as that a job was cancelled.
    pub(super) fn text(title: &str, text: String) -> Self {
        Self {
            heading: title.to_owned(),
            error: Some(text),
            errors: Vec::new(),
            skipped: Vec::new(),
            links: LeftOutLinks::default(),
            more_errors: 0,
            more_skipped: 0,
            sections: Vec::new(),
            counts: None,
        }
    }

    /// How many items are listed or counted here, those of the sections too.
    fn item_count(&self) -> usize {
        self.errors.len()
            + self.skipped.len()
            + self
                .sections
                .iter()
                .map(|(_, s)| s.item_count())
                .sum::<usize>()
    }

    /// The report as it is kept after the job: with no more than `limit`
    /// failed and skipped items, the rest counted.
    pub(super) fn kept(this: &Rc<Self>, limit: usize) -> Rc<Self> {
        if this.item_count() <= limit {
            return this.clone();
        }
        let mut room = limit;
        Rc::new(this.cut(&mut room))
    }

    /// A copy with at most `room` items, the rest counted.
    fn cut(&self, room: &mut usize) -> Self {
        let errors = self.errors.len().min(*room);
        *room -= errors;
        let skipped = self.skipped.len().min(*room);
        *room -= skipped;
        Self {
            heading: self.heading.clone(),
            error: self.error.clone(),
            errors: self.errors[..errors].to_vec(),
            skipped: self.skipped[..skipped].to_vec(),
            links: self.links.clone(),
            more_errors: self.more_errors + (self.errors.len() - errors) as u64,
            more_skipped: self.more_skipped + (self.skipped.len() - skipped) as u64,
            sections: self
                .sections
                .iter()
                .map(|(name, section)| (name.clone(), section.cut(room)))
                .collect(),
            counts: self.counts.clone(),
        }
    }

    fn failed(&self) -> u64 {
        self.errors.len() as u64 + self.more_errors
    }

    fn skipped_count(&self) -> u64 {
        self.skipped.len() as u64 + self.more_skipped
    }

    /// The counts of failed and skipped items, when the job got that far.
    fn summary(&self) -> Option<String> {
        if self.counts.is_some() {
            return self.counts.clone();
        }
        let mut parts = Vec::new();
        if self.failed() > 0 {
            // Translators: how many items of a job failed.
            parts.push(ngettext("1 failed", "{n} failed", self.failed()));
        }
        if !self.links.is_empty() {
            // Translators: how many links of an archive were not created, as they lead outside the destination.
            parts.push(ngettext(
                "1 unsafe link left out",
                "{n} unsafe links left out",
                self.links.count(),
            ));
        }
        if self.skipped_count() > 0 {
            // Translators: how many items of a job were skipped.
            parts.push(ngettext("1 skipped", "{n} skipped", self.skipped_count()));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// Each of the first `limit` items: its full path and why.
    fn items(&self, limit: usize) -> impl Iterator<Item = (String, String)> {
        let skipped = pgettext("reason of an item in a list", "Skipped");
        self.errors
            .iter()
            .chain(self.links.listed())
            .map(|error| (listed_place(&error.location), listed_reason(error)))
            .chain(
                self.skipped
                    .iter()
                    .map(move |location| (listed_place(location), skipped.clone())),
            )
            .take(limit)
    }

    /// The line saying how many items a list of `limit` leaves out.
    fn left_out(&self, limit: usize) -> Option<String> {
        let kept = self.errors.len() + self.links.listed().len() + self.skipped.len();
        let all = self.failed() + self.skipped_count() + self.links.count();
        let left = all - kept.min(limit) as u64;
        // Translators: the end of a shortened list of items.
        (left > 0).then(|| ngettext("and 1 more", "and {n} more", left))
    }

    /// Adds what this report lists to `blocks`, with at most `room` items.
    fn blocks_into(&self, room: &mut usize, blocks: &mut Vec<Block>) {
        if let Some(error) = &self.error {
            blocks.push(Block::Text(error.clone()));
        }
        let limit = *room;
        for (path, reason) in self.items(limit) {
            *room -= 1;
            blocks.push(Block::Item(path, reason));
        }
        if let Some(line) = self.left_out(limit) {
            blocks.push(Block::More(line));
        }
        for (name, section) in &self.sections {
            blocks.push(Block::Name(name.clone()));
            section.blocks_into(room, blocks);
        }
    }

    /// What the list shows, with at most `limit` items.
    fn blocks(&self, mut limit: usize) -> Vec<Block> {
        let mut blocks = Vec::new();
        self.blocks_into(&mut limit, &mut blocks);
        blocks
    }

    /// The list as plain text: each item's full path and, indented under it,
    /// why. At most `limit` items, then how many are left out.
    pub(super) fn list(&self, limit: usize) -> String {
        let mut text = String::new();
        for block in self.blocks(limit) {
            // Writing to a string cannot fail.
            let _ = match block {
                Block::Name(name) => {
                    let gap = if text.is_empty() { "" } else { "\n" };
                    writeln!(text, "{gap}{name}")
                }
                Block::Text(line) | Block::More(line) => writeln!(text, "{line}"),
                Block::Item(path, reason) => {
                    let reason = reason.replace('\n', "\n    ");
                    writeln!(text, "{path}\n    {reason}")
                }
            };
        }
        text
    }

    /// The same list on screen: space between the items, and the reasons
    /// indented by a margin, so that their wrapped lines are indented too.
    fn fill(&self, view: &gtk::TextView, limit: usize) {
        let buffer = view.buffer();
        let item = gtk::TextTag::builder().pixels_above_lines(8).build();
        let name_tag = gtk::TextTag::builder()
            .pixels_above_lines(14)
            .weight(700)
            .build();
        let reason_tag = gtk::TextTag::builder()
            .left_margin(view.left_margin() + 24)
            .build();
        buffer.tag_table().add(&item);
        buffer.tag_table().add(&name_tag);
        buffer.tag_table().add(&reason_tag);
        let mut end = buffer.end_iter();
        for block in self.blocks(limit) {
            match block {
                Block::Name(name) => {
                    buffer.insert_with_tags(&mut end, &format!("{name}\n"), &[&name_tag]);
                }
                Block::Text(line) => buffer.insert(&mut end, &format!("{line}\n")),
                Block::Item(path, reason) => {
                    buffer.insert_with_tags(&mut end, &format!("{path}\n"), &[&item]);
                    buffer.insert_with_tags(&mut end, &format!("{reason}\n"), &[&reason_tag]);
                }
                Block::More(line) => {
                    buffer.insert_with_tags(&mut end, &format!("{line}\n"), &[&item]);
                }
            }
        }
        buffer.place_cursor(&buffer.start_iter());
    }

    /// `notice` with the "Details" button that lists this failure.
    pub(super) fn attach(failure: Rc<Self>, notice: Notice) -> Notice {
        // The toast keeps the usual duration: a longer one would hold back the
        // notices queued behind it.
        notice.high().action(gettext("Details"), move |window| {
            present(std::slice::from_ref(&failure), window);
        })
    }
}

/// The dialog of `reports` (oldest first), open on the newest; with several of
/// them, two buttons step through the older ones.
#[allow(clippy::too_many_lines)]
pub(super) fn present(reports: &[Rc<Failure>], window: &LcmdWindow) {
    let Some(newest) = reports.last() else {
        return;
    };
    let (dialog, content) = crate::dialogs::dialog_defaults::form(
        &newest.heading,
        None,
        crate::dialogs::dialog_defaults::LARGE_WIDTH,
    );
    content.set_widget_name("failure-details");
    content.set_spacing(6);
    dialog.set_content_height(480);
    let heading = content.first_child().and_downcast::<gtk::Label>();
    let navigation = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let older = arrow_button(
        "go-previous-symbolic",
        "failure-older",
        &gettext("Older report"),
    );
    let newer = arrow_button(
        "go-next-symbolic",
        "failure-newer",
        &gettext("Newer report"),
    );
    let position = gtk::Label::new(None);
    position.set_widget_name("failure-position");
    navigation.append(&older);
    navigation.append(&position);
    navigation.append(&newer);
    navigation.set_visible(reports.len() > 1);
    content.append(&navigation);
    let summary = gtk::Label::new(None);
    summary.set_xalign(0.0);
    summary.set_wrap(true);
    summary.add_css_class("dim-label");
    content.append(&summary);
    let view = gtk::TextView::new();
    view.set_widget_name("failure-list");
    view.set_editable(false);
    view.set_accepts_tab(false);
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_left_margin(6);
    view.set_right_margin(6);
    view.set_top_margin(6);
    view.set_bottom_margin(6);
    crate::a11y::label(&view, &gettext("Failed and skipped items"));
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .has_frame(true)
        .min_content_height(120)
        .child(&view)
        .build();
    content.append(&scroller);
    let buttons = crate::dialogs::dialog_defaults::button_row();
    let copy = gtk::Button::with_label(&gettext("Copy text"));
    copy.set_widget_name("failure-copy");
    copy.set_tooltip_text(Some(&gettext("Copy the whole list")));
    let close = gtk::Button::with_label(&gettext("Close"));
    close.set_widget_name("failure-close");

    let reports: Rc<[Rc<Failure>]> = reports.into();
    let shown = Rc::new(Cell::new(reports.len() - 1));
    let show: Rc<dyn Fn()> = {
        let (reports, shown) = (reports.clone(), shown.clone());
        let (dialog, view, copy) = (dialog.downgrade(), view.downgrade(), copy.downgrade());
        let (older, newer) = (older.downgrade(), newer.downgrade());
        let position = position.clone();
        Rc::new(move || {
            let index = shown.get();
            let failure = &reports[index];
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_title(&failure.heading);
            }
            if let Some(heading) = &heading {
                heading.set_label(&failure.heading);
            }
            // Translators: which of the kept reports of failed jobs is shown, the oldest is 1.
            position.set_label(
                &gettext("Report {number} of {count}")
                    .fill(&[("number", &(index + 1)), ("count", &reports.len())]),
            );
            let text = failure.summary();
            summary.set_visible(text.is_some());
            summary.set_label(text.as_deref().unwrap_or_default());
            if let Some(view) = view.upgrade() {
                view.set_buffer(Some(&gtk::TextBuffer::new(None)));
                failure.fill(&view, ITEMS_SHOWN);
            }
            if let Some(copy) = copy.upgrade() {
                copy.set_label(&gettext("Copy text"));
            }
            if let (Some(older), Some(newer)) = (older.upgrade(), newer.upgrade()) {
                let (back, forth) = (index > 0, index + 1 < reports.len());
                // The focus moves off a button that stops working.
                if !back && older.has_focus() {
                    newer.set_sensitive(true);
                    newer.grab_focus();
                } else if !forth && newer.has_focus() {
                    older.set_sensitive(true);
                    older.grab_focus();
                }
                older.set_sensitive(back);
                newer.set_sensitive(forth);
            }
        })
    };
    show();
    for (button, older_one) in [(&older, true), (&newer, false)] {
        let (show, shown, reports) = (show.clone(), shown.clone(), reports.clone());
        let position = position.clone();
        button.connect_clicked(move |button| {
            let index = shown.get();
            shown.set(if older_one {
                index.saturating_sub(1)
            } else {
                (index + 1).min(reports.len() - 1)
            });
            show();
            let said = format!("{}, {}", position.label(), reports[shown.get()].heading);
            crate::a11y::announce(button, &said);
        });
    }
    copy.connect_clicked(move |button| {
        button
            .clipboard()
            .set_text(&reports[shown.get()].list(usize::MAX));
        // Translators: the label of the Copy button once it has copied.
        button.set_label(&gettext("Copied"));
        crate::a11y::announce(button, &gettext("Copied the whole list"));
    });
    let weak = dialog.downgrade();
    close.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    buttons.append(&copy);
    buttons.append(&close);
    content.append(&buttons);
    dialog.set_default_widget(Some(&close));
    crate::dialogs::dialog_defaults::initial_focus(&dialog, &close);
    crate::a11y::name_controls(content.upcast_ref());
    dialog.present(Some(window));
}

fn arrow_button(icon: &str, name: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_widget_name(name);
    button.set_tooltip_text(Some(label));
    crate::a11y::label(&button, label);
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_in_a_message_become_names() {
        for (message, expected) in [
            (
                "permission denied: /home/a user/long folder/report.txt",
                "permission denied: report.txt",
            ),
            (
                "I/O error at /srv/x/data.bin: Input/output error",
                "I/O error at data.bin: Input/output error",
            ),
            (
                "location not found: sftp://me@host/var/www/index.html",
                "location not found: index.html",
            ),
            (
                "permission denied: C:\\Users\\me\\notes.txt",
                "permission denied: notes.txt",
            ),
            ("cannot move /a/one to /b/two", "cannot move one to two"),
            (
                "Could not restore to \u{201c}/a/b c/d\u{201d}",
                "Could not restore to \u{201c}d\u{201d}",
            ),
            ("read and/or write failed", "read and/or write failed"),
            ("archive CRC mismatch", "archive CRC mismatch"),
        ] {
            assert_eq!(without_folders(message), expected, "{message}");
        }
    }

    #[test]
    fn a_reason_names_its_item_and_long_names_are_shortened() {
        let error = |path: &str, message: &str| JobError {
            location: Location::local(path),
            message: message.to_owned().into(),
        };
        assert_eq!(
            item_reason(&error("/a/b.txt", "source and destination are the same")),
            "source and destination are the same (b.txt)"
        );
        // A colon in a folder's name does not cut the path short.
        assert_eq!(
            item_reason(&error("/a/x: y/b.txt", "permission denied: /a/x: y/b.txt")),
            "permission denied: b.txt"
        );
        let long = format!("/a/{}.txt", "n".repeat(200));
        let reason = item_reason(&error(&long, &format!("permission denied: {long}")));
        assert!(reason.chars().count() < 70, "{reason}");
        assert!(reason.ends_with("nnn.txt"), "{reason}");
    }

    #[test]
    fn a_listed_reason_does_not_repeat_the_items_own_path() {
        let outcome = Outcome::Partial {
            errors: [
                "permission denied: /a/b.txt",
                "permission denied: /a/b.txt\nIt is in use.",
                "permission denied: /c/b.txt",
                "I/O error at /a/b.txt: broken",
            ]
            .into_iter()
            .map(|message| JobError {
                location: Location::local("/a/b.txt"),
                message: message.to_owned().into(),
            })
            .collect(),
            skipped: Vec::new(),
            links: LeftOutLinks::default(),
        };
        assert_eq!(
            Failure::of("Copy", &outcome).unwrap().list(ITEMS_SHOWN),
            "/a/b.txt\n    permission denied\n\
             /a/b.txt\n    permission denied\n    It is in use.\n\
             /a/b.txt\n    permission denied: /c/b.txt\n\
             /a/b.txt\n    I/O error at /a/b.txt: broken\n"
        );
    }

    #[test]
    fn a_known_failure_is_said_in_plain_words_with_the_technical_text_under_it() {
        let denied = || {
            FailureText::of(&lcmd_core::VfsError::PermissionDenied(
                "/a/b.txt".to_owned(),
            ))
        };
        let error = JobError {
            location: Location::local("/a/b.txt"),
            message: denied(),
        };
        assert_eq!(
            item_reason(&error),
            "You do not have permission to do this (b.txt)"
        );
        assert_eq!(
            listed_reason(&error),
            "You do not have permission to do this.\npermission denied"
        );
        assert_eq!(
            short_failure(&denied()),
            "You do not have permission to do this"
        );
        assert_eq!(
            Failure::of("Copy", &Outcome::Failed(denied()))
                .unwrap()
                .list(ITEMS_SHOWN),
            "You do not have permission to do this.\npermission denied: /a/b.txt\n"
        );
    }

    #[test]
    fn the_list_is_capped_and_the_copy_is_whole() {
        let outcome = Outcome::Partial {
            errors: (0..20_000)
                .map(|index| JobError {
                    location: Location::local(format!("/folder/{index}")),
                    message: "no".to_owned().into(),
                })
                .collect(),
            skipped: vec![Location::local("/folder/skipped")],
            links: LeftOutLinks::default(),
        };
        let failure = Failure::of("Copy", &outcome).unwrap();
        let shown = failure.list(ITEMS_SHOWN);
        assert_eq!(shown.lines().count(), 2 * ITEMS_SHOWN + 1);
        assert!(shown.ends_with("and 19001 more\n"), "{shown}");
        let all = failure.list(usize::MAX);
        assert_eq!(all.lines().count(), 2 * 20_001);
        assert!(all.ends_with("/folder/skipped\n    Skipped\n"));
    }

    #[test]
    fn a_kept_report_is_bounded_and_still_counts_everything() {
        let outcome = Outcome::Partial {
            errors: (0..30)
                .map(|index| JobError {
                    location: Location::local(format!("/folder/{index}")),
                    message: "no".to_owned().into(),
                })
                .collect(),
            skipped: (0..5)
                .map(|index| Location::local(format!("/skipped/{index}")))
                .collect(),
            links: LeftOutLinks::default(),
        };
        let failure = Rc::new(Failure::of("Copy", &outcome).unwrap());
        assert!(Rc::ptr_eq(&failure, &Failure::kept(&failure, 35)));
        let kept = Failure::kept(&failure, 32);
        assert_eq!((kept.errors.len(), kept.skipped.len()), (30, 2));
        let kept = Failure::kept(&failure, 10);
        assert_eq!((kept.errors.len(), kept.skipped.len()), (10, 0));
        assert_eq!(kept.summary(), failure.summary());
        assert!(kept.list(usize::MAX).ends_with("and 25 more\n"));
    }

    #[test]
    fn left_out_links_are_listed_with_their_target_and_counted() {
        let links = (0..1000)
            .map(|index| JobError {
                location: Location::local(format!("/a.tar/{index}")),
                message: "the link leads outside the destination folder: /etc"
                    .to_owned()
                    .into(),
            })
            .collect();
        let outcome = Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![Location::local("/folder/skipped")],
            links: LeftOutLinks::new(links, 5000),
        };
        let failure = Failure::of("Unpack", &outcome).unwrap();
        assert_eq!(
            failure.summary().unwrap(),
            "5000 unsafe links left out · 1 skipped"
        );
        let shown = failure.list(ITEMS_SHOWN);
        assert!(
            shown
                .starts_with("/a.tar/0\n    the link leads outside the destination folder: /etc\n"),
            "{shown}"
        );
        assert!(shown.ends_with("and 4001 more\n"), "{shown}");
        // The links that were only counted are missing from the whole list too.
        let all = failure.list(usize::MAX);
        assert!(all.ends_with("/folder/skipped\n    Skipped\nand 4000 more\n"));
    }
}
