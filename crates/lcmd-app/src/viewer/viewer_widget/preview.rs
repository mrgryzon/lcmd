//! The Preview mode: the file as it is meant to look. A picture is shown by
//! the image page, a document by [`DocumentView`].

use std::rc::Rc;
use std::thread;

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::viewer::ViewerFile;
use lcmd_core::viewer::markdown::{self, Document, MAX_SOURCE_BYTES};
pub(super) use lcmd_core::viewer::preview::PreviewKind;
use lcmd_core::viewer::preview::preview_kind;

use super::syntax::SyntaxChoice;
use super::{
    Event, Inner, Position, ViewerMode, focus_content, replace_operation_cancel, set_mode,
};
use crate::i18n::{Fill, gettext};
use crate::viewer::document_view::cut_notes;

/// What the file can be rendered as now. Full screen shows pictures only.
pub(super) fn kind(inner: &Inner) -> Option<PreviewKind> {
    if inner.immersive.get() {
        Some(PreviewKind::Picture)
    } else {
        inner.preview_kind.get()
    }
}

/// Whether the mode shown is the preview of a picture.
pub(super) fn shows_picture(inner: &Inner) -> bool {
    (inner.mode.get() == ViewerMode::Preview && kind(inner) == Some(PreviewKind::Picture))
        || super::plugin::shows_picture(inner)
}

/// Whether the mode shown is the preview of a document.
pub(super) fn shows_document(inner: &Inner) -> bool {
    inner.mode.get() == ViewerMode::Preview && kind(inner) == Some(PreviewKind::Markdown)
}

/// Shows or hides the Preview button for what the file is and the syntax now
/// in force, and follows a change while the preview is shown.
pub(super) fn update_preview_kind(inner: &Rc<Inner>) {
    let language = match inner.syntax_choice.get() {
        SyntaxChoice::Language(language) => Some(language),
        SyntaxChoice::Auto | SyntaxChoice::Plain => inner.syntax_detected.get(),
    };
    let found = preview_kind(inner.picture.get(), language);
    let old = inner.preview_kind.replace(found);
    inner.mode_buttons[2].set_visible(found.is_some());
    if old != found && inner.mode.get() == ViewerMode::Preview {
        inner.document.clear();
        set_mode(
            inner,
            if found.is_some() {
                ViewerMode::Preview
            } else {
                ViewerMode::Text
            },
        );
    }
}

/// Forgets what was rendered (another file is opened).
pub(super) fn forget(inner: &Inner) {
    inner.document.clear();
    inner.preview_kind.set(None);
    inner.mode_buttons[2].set_visible(false);
}

/// Shows the document with the line `line` of its source on top (none: where
/// it was), reading it in the background the first time.
pub(super) fn show_document(inner: &Rc<Inner>, line: Option<u64>) {
    if inner.document.is_loaded() {
        if let Some(line) = line {
            inner.document.jump_to_line(line);
        }
        status(inner);
        return;
    }
    let Some(file) = super::unpacked::text_file(inner) else {
        return;
    };
    inner.document_line.set(line.unwrap_or(0));
    let (cancel, generation) = replace_operation_cancel(inner);
    inner.position.set(Position::Released);
    let limit = inner.syntax_limit.get().min(MAX_SOURCE_BYTES);
    // A member longer than the preview limit was copied only in part.
    let partial = inner
        .member
        .as_ref()
        .is_some_and(|member| member.cut_at.is_some());
    let sender = inner.sender.clone();
    inner.status.set_text(&gettext("Loading…"));
    if let Err(error) = thread::Builder::new()
        .name("viewer-document".into())
        .spawn(move || {
            let result = read_document(&file, limit, partial, &cancel);
            if let Some(result) = result.transpose()
                && !cancel.is_cancelled()
            {
                let _ = sender.send((generation, Event::Document(result)));
            }
        })
    {
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start preview: {error}").fill(&[("error", &error)]));
    }
}

/// The first `limit` bytes of the file, in its encoding, as blocks; `None`
/// when cancelled.
fn read_document(
    file: &ViewerFile,
    limit: u64,
    partial: bool,
    cancel: &CancelToken,
) -> Result<Option<Document>, String> {
    let wanted = usize::try_from(file.len().min(limit)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(wanted);
    while bytes.len() < wanted {
        let chunk = file
            .read_bytes(bytes.len() as u64, wanted - bytes.len(), cancel)
            .map_err(|error| error.to_string())?;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    let cut = partial || file.len() > limit;
    let (decoded, _) = file.encoding().decode_with_bom_removal(&bytes);
    let mut text: &str = &decoded;
    if cut && let Some(end) = text.rfind('\n') {
        // Whole lines only.
        text = &text[..=end];
    }
    Ok(markdown::parse(text, cut, cancel))
}

/// The document arrived (or failed).
pub(super) fn handle_document(inner: &Rc<Inner>, result: Result<Document, String>) {
    match result {
        Err(error) => {
            if shows_document(inner) {
                set_mode(inner, ViewerMode::Text);
            }
            inner
                .status
                // Translators: {error} is the reason the preview could not be made.
                .set_text(&gettext("Cannot preview the file: {error}").fill(&[("error", &error)]));
        }
        Ok(document) => {
            if !shows_document(inner) {
                return;
            }
            inner.document.show(document, inner.document_line.get());
            status(inner);
        }
    }
    super::text::notify_ready(inner);
}

/// The status line of a previewed document.
fn status(inner: &Inner) {
    let path = super::modes::shown_name(inner);
    let text = if cut_notes(&inner.document.cuts()).is_empty() {
        // Translators: viewer status of the rendered view; {path} is the file.
        gettext("{path} — preview")
    } else {
        // Translators: viewer status of the rendered view; {path} is the file.
        gettext("{path} — preview, not complete")
    };
    inner.status.set_text(&text.fill(&[("path", &path)]));
}

/// Leaves the preview of a document for its text at the same place, for what
/// only the text can do (searching, going to an offset).
pub(super) fn to_text(inner: &Rc<Inner>) {
    if shows_document(inner) {
        set_mode(inner, ViewerMode::Text);
        focus_content(inner);
    }
}
