//! The Formatted mode: the text re-indented by `lcmd_core::viewer::format`
//! (JSON, JSONC and XML) and shown by the text view as a file of its own.
//!
//! The formatted text is made by a worker thread into a temporary file that
//! becomes a second `ViewerFile`, so paging, searching, line numbers and syntax
//! colours work on it as on any file. Search and the line status use the
//! formatted file; Go to offset and the Hex view use the bytes of the real file
//! (the offset box then leaves the Formatted view for the Text view).

use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use gtk::prelude::*;
use lcmd_core::viewer::ViewerFile;
use lcmd_core::viewer::format::{FormatKind, FormatReport};
use lcmd_core::viewer::syntax::Language;

use super::syntax::{SyntaxChoice, effective_language};
use super::{Event, Formatted, Inner, Position, ViewerMode, replace_operation_cancel, set_mode};
use crate::i18n::{Fill, gettext, ngettext};

/// The file the current mode reads lines, matches and offsets from: the
/// formatted text in the Formatted mode (none while it is made), else the
/// file itself.
pub(super) fn mode_file(inner: &Inner) -> Option<Arc<ViewerFile>> {
    if matches!(inner.mode.get(), ViewerMode::Plugin(_)) {
        super::plugin::text_file(inner)
    } else if inner.mode.get() == ViewerMode::Formatted {
        inner
            .formatted
            .borrow()
            .as_ref()
            .map(|formatted| Arc::clone(&formatted.file))
    } else if inner.mode.get() == ViewerMode::Hex {
        inner.file.borrow().clone()
    } else {
        super::unpacked::text_file(inner)
    }
}

/// What the file can be reformatted as: by the syntax chosen by hand, else the
/// one found for the file (also while colours are off).
fn wanted_kind(inner: &Inner) -> Option<FormatKind> {
    let language: Option<&'static Language> = match inner.syntax_choice.get() {
        SyntaxChoice::Language(language) => Some(language),
        SyntaxChoice::Auto | SyntaxChoice::Plain => inner.syntax_detected.get(),
    };
    language.and_then(FormatKind::of_language)
}

/// Shows or hides the Formatted button for the syntax now in force, drops the
/// formatted text of another kind, and leaves the Formatted mode when the file
/// can no longer be reformatted.
pub(super) fn update_format_kind(inner: &Rc<Inner>) {
    let kind = wanted_kind(inner);
    inner.format_kind.set(kind);
    inner.mode_buttons[4].set_visible(kind.is_some());
    let stale = inner
        .formatted
        .borrow()
        .as_ref()
        .is_some_and(|formatted| Some(formatted.kind) != kind);
    if stale {
        if let Some(formatted) = inner.formatted.take() {
            formatted.file.cancel();
        }
        if inner.mode.get() == ViewerMode::Formatted {
            if kind.is_some() {
                request_format(inner);
            } else {
                set_mode(inner, ViewerMode::Text);
            }
        }
    }
}

/// Forgets the formatted text (another file is opened).
pub(super) fn forget(inner: &Inner) {
    if let Some(formatted) = inner.formatted.take() {
        formatted.file.cancel();
    }
    inner.format_kind.set(None);
    inner.mode_buttons[4].set_visible(false);
}

/// Makes the formatted text in the background; the page shows when it is done.
pub(super) fn request_format(inner: &Rc<Inner>) {
    let (Some(file), Some(kind)) = (super::unpacked::text_file(inner), inner.format_kind.get())
    else {
        return;
    };
    let (cancel, generation) = replace_operation_cancel(inner);
    inner.position.set(Position::Released);
    let path = inner.unpacked.borrow().as_ref().map_or_else(
        || inner.path.clone(),
        |unpacked| unpacked.copy.path().to_path_buf(),
    );
    let limit = inner.syntax_limit.get();
    let encoding = file.encoding();
    let sender = inner.sender.clone();
    inner.status.set_text(&gettext("Formatting…"));
    if let Err(error) = thread::Builder::new()
        .name("viewer-format".into())
        .spawn(move || {
            let result = ViewerFile::open_formatted(&path, encoding, kind, limit, &cancel)
                .map(|(file, report)| (Arc::new(file), kind, report))
                .map_err(|error| error.to_string());
            if !cancel.is_cancelled() {
                let _ = sender.send((generation, Event::Format(result)));
            }
        })
    {
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start formatter: {error}").fill(&[("error", &error)]));
    }
}

/// The formatted text arrived (or failed): show it from the top.
pub(super) fn handle_format(
    inner: &Rc<Inner>,
    result: Result<(Arc<ViewerFile>, FormatKind, FormatReport), String>,
) {
    match result {
        Err(error) => {
            if inner.mode.get() == ViewerMode::Formatted {
                set_mode(inner, ViewerMode::Text);
            }
            inner
                .status
                // Translators: {error} is the reason the text could not be formatted.
                .set_text(&gettext("Cannot format the text: {error}").fill(&[("error", &error)]));
        }
        Ok((file, kind, report)) => {
            if inner.mode.get() != ViewerMode::Formatted || inner.format_kind.get() != Some(kind) {
                file.cancel();
                return;
            }
            file.set_syntax(effective_language(inner));
            inner
                .formatted
                .replace(Some(Formatted { kind, file, report }));
            inner.current_offset.set(0);
            let line = inner.format_line.take();
            super::modes::reload_text_at(inner, line);
        }
    }
}

/// The status line of the Formatted mode.
pub(super) fn status_text(inner: &Inner, lines: u64) -> Option<String> {
    let formatted = inner.formatted.borrow();
    let formatted = formatted.as_ref()?;
    let path = super::modes::shown_name(inner);
    Some(if formatted.report.input_truncated {
        // Translators: viewer status of the formatted view; {path} is the file,
        // {size} the part of it that was formatted, such as "32 MiB", and {n}
        // the number of lines.
        ngettext(
            "{path} — formatted, first {size} only, 1 line",
            "{path} — formatted, first {size} only, {n} lines",
            lines,
        )
        .fill(&[
            ("path", &path),
            (
                "size",
                &crate::appearance::size_format::format(inner.syntax_limit.get()),
            ),
        ])
    } else {
        // Translators: viewer status of the formatted view; {path} is the file
        // and {n} the number of lines of the formatted text.
        ngettext(
            "{path} — formatted, 1 line",
            "{path} — formatted, {n} lines",
            lines,
        )
        .fill(&[("path", &path)])
    })
}
