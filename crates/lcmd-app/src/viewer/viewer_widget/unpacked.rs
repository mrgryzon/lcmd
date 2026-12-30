//! A compressed single file (`app.log.1.gz`) or a message saved by Outlook: the text
//! and hex-free views show the text inside, taken out into a temporary file by a
//! worker thread. The Hex and Metadata views are of the file itself.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use lcmd_core::CancelToken;
use lcmd_core::vfs::archive::{Codec, is_memory_limit, may_be_outlook_message, single_compressed};
use lcmd_core::viewer::syntax::Language;
use lcmd_core::viewer::{SpooledFile, ViewerFile};

use super::loading::{detect_mode, looks_binary};
use super::{Event, Found, Inner, ViewerMode};
use crate::i18n::{Fill, gettext};

/// How the text is in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Packed {
    /// Compressed.
    Codec(Codec),
    /// The header and the text of a message saved by Outlook.
    Message,
}

impl Packed {
    /// By the name and the start of the file.
    pub(super) fn of(name: &str, head: &[u8]) -> Option<Self> {
        single_compressed(name, head)
            .map(Self::Codec)
            .or_else(|| may_be_outlook_message(name, head).then_some(Self::Message))
    }
}

/// The content of a compressed file.
pub(super) struct Unpacked {
    packed: Packed,
    pub(super) file: Arc<ViewerFile>,
    /// The temporary file, removed with this value.
    pub(super) copy: SpooledFile,
    /// The size of what was unpacked, when there is more.
    cut: Option<u64>,
    /// Why the data could not be read to its end, and whether that is the
    /// memory it needs.
    damaged: Option<(String, bool)>,
}

/// What the worker found.
pub(super) struct Opened {
    pub(super) file: Arc<ViewerFile>,
    pub(super) found: Found,
    pub(super) language: Option<&'static Language>,
    /// `Ok(None)`: the content is not text, so the file is shown as it is.
    pub(super) content: Result<Option<Unpacked>, String>,
}

/// The name of the content: without the suffix of the compression.
fn inner_name(name: &Path) -> PathBuf {
    let compressed = name.extension().is_some_and(|extension| {
        ["gz", "bz2", "xz", "zst", "zstd"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    });
    if compressed {
        name.with_extension("")
    } else {
        name.to_path_buf()
    }
}

/// Unpacks the file that was opened, in the background; the viewer goes on
/// with [`Event::Unpacked`].
pub(super) fn start(
    inner: &Rc<Inner>,
    file: Arc<ViewerFile>,
    mut found: Found,
    language: Option<&'static Language>,
    packed: Packed,
) -> std::io::Result<()> {
    let cancel = inner.open_cancel.borrow().clone();
    let generation = inner.generation.get();
    let path = inner.path.clone();
    let name = inner_name(&inner.name);
    let encoding = inner.watch.encoding.borrow().clone();
    let limit = inner.unpack_limit.get();
    let preview = !inner.full;
    let sender = inner.sender.clone();
    let gate = inner.open_gate.clone();
    inner.busy.set(true);
    if packed != Packed::Message {
        inner.status.set_text(&gettext("Unpacking…"));
    }
    thread::Builder::new()
        .name("viewer-unpack".into())
        .spawn(move || {
            let content = read(&path, &name, &encoding, packed, limit, preview, &cancel);
            let (content, language) = match content {
                Ok(Some((unpacked, mode, inside))) => {
                    found.mode = mode;
                    (Ok(Some(unpacked)), inside)
                }
                Ok(None) => (Ok(None), language),
                Err(error) => (Err(error.to_string()), language),
            };
            let _gate = gate.lock().ok();
            if !cancel.is_cancelled() {
                let opened = Opened {
                    file,
                    found,
                    language,
                    content,
                };
                let _ = sender.send((generation, Event::Unpacked(Box::new(opened))));
            }
        })
        .map(drop)
}

type Content = (Unpacked, ViewerMode, Option<&'static Language>);

fn read(
    path: &Path,
    name: &Path,
    encoding: &str,
    packed: Packed,
    limit: u64,
    preview: bool,
    cancel: &CancelToken,
) -> std::io::Result<Option<Content>> {
    let (copy, damaged) = match packed {
        Packed::Codec(codec) => SpooledFile::unpack(path, codec, limit, cancel)?,
        Packed::Message => match SpooledFile::outlook_text(path, limit, cancel)? {
            Some(copy) => (copy, None),
            None => return Ok(None),
        },
    };
    let file = if encoding.is_empty() {
        ViewerFile::open(copy.path(), None)?
    } else {
        ViewerFile::open_with_label(copy.path(), encoding)?
    };
    let sample = file.read_bytes(0, 4096, cancel)?;
    // Only text: an archive or a picture inside stays what the file is. The
    // preview never shows the text of a key.
    if looks_binary(&sample)
        || lcmd_core::image::recognise(&sample, name.as_os_str()).is_some()
        || (preview && lcmd_core::metadata::is_certificate_text(&sample, &name.to_string_lossy()))
    {
        return Ok(None);
    }
    let mode = detect_mode(&sample, name.as_os_str());
    let language = super::syntax::detect_language(name, &sample);
    let unpacked = Unpacked {
        packed,
        cut: copy.truncated().then(|| file.len()),
        file: Arc::new(file),
        copy,
        damaged: damaged.map(|error| (error.to_string(), is_memory_limit(&error))),
    };
    Ok(Some((unpacked, mode, language)))
}

/// The file whose lines the text views show: the content of a compressed
/// file or the text of a message, else the file itself.
pub(super) fn text_file(inner: &Inner) -> Option<Arc<ViewerFile>> {
    inner
        .unpacked
        .borrow()
        .as_ref()
        .map(|unpacked| Arc::clone(&unpacked.file))
        .or_else(|| inner.file.borrow().clone())
}

/// Whether the mode shows the content of a compressed file.
fn shows_content(mode: ViewerMode) -> bool {
    !matches!(mode, ViewerMode::Hex | ViewerMode::Metadata)
}

/// Whether going between the two modes goes between the file and its content,
/// whose offsets are not the same.
pub(super) fn changes_file(inner: &Inner, from: ViewerMode, to: ViewerMode) -> bool {
    inner.unpacked.borrow().is_some() && shows_content(from) != shows_content(to)
}

/// The path as the status line shows it for the content of a compressed file,
/// with what is missing of it. `member_cut`: only this much of the compressed
/// file was read.
pub(super) fn name(inner: &Inner, member_cut: Option<u64>) -> Option<String> {
    if let Some(error) = inner.unpack_error.borrow().as_ref() {
        // Translators: viewer status; {path} is a compressed file and {error}
        // why nothing of its content could be read.
        return Some(
            gettext("{path} (cannot unpack: {error})")
                .fill(&[("path", &inner.shown), ("error", error)]),
        );
    }
    let unpacked = inner.unpacked.borrow();
    let unpacked = unpacked
        .as_ref()
        .filter(|_| shows_content(inner.mode.get()))?;
    let size = crate::appearance::size_format::format;
    let path = &inner.shown;
    Some(if unpacked.packed == Packed::Message {
        // Of a file that was only read in part, the end of the text may be missing, too.
        let cut = unpacked.cut.or(member_cut.map(|_| unpacked.file.len()));
        if let Some(shown) = cut {
            // Translators: viewer status; {path} is an e-mail message, {size} the
            // part of its text that is shown, such as "10 MiB".
            gettext("{path} (text of the message, first {size} only)")
                .fill(&[("path", path), ("size", &size(shown))])
        } else {
            // Translators: viewer status; {path} is an e-mail message whose text is
            // shown.
            gettext("{path} (text of the message)").fill(&[("path", path)])
        }
    } else if let Some(read) = member_cut {
        // Translators: viewer status; {path} is a compressed file, {size} the
        // part of it that was read, such as "10 MiB".
        gettext("{path} (unpacked from the first {size} of the compressed file)")
            .fill(&[("path", path), ("size", &size(read))])
    } else if let Some(shown) = unpacked.cut {
        // Translators: viewer status; {path} is a compressed file, {size} the
        // part of its content that is shown, such as "10 MiB".
        gettext("{path} (unpacked, first {size} only)")
            .fill(&[("path", path), ("size", &size(shown))])
    } else if let Some((error, true)) = &unpacked.damaged {
        // Translators: viewer status; {path} is a compressed file and {error}
        // why the rest of it is not shown ("needs too much memory to show").
        gettext("{path} (unpacked only in part, the rest {error})")
            .fill(&[("path", path), ("error", error)])
    } else if let Some((error, false)) = &unpacked.damaged {
        // Translators: viewer status; {path} is a compressed file and {error}
        // why it could not be read to its end.
        gettext("{path} (damaged, unpacked only in part: {error})")
            .fill(&[("path", path), ("error", error)])
    } else {
        // Translators: viewer status; {path} is a compressed file whose
        // content is shown.
        gettext("{path} (unpacked)").fill(&[("path", path)])
    })
}

/// Whether something of the content is missing, which the status line must
/// show whole.
pub(super) fn incomplete(inner: &Inner) -> bool {
    inner
        .unpacked
        .borrow()
        .as_ref()
        .is_some_and(|unpacked| unpacked.cut.is_some() || unpacked.damaged.is_some())
}
