//! Paste of clipboard content that is not files: text and common images become
//! a new file in the target folder.
//!
//! [`paste_content`] runs when the clipboard holds no files. It reads an image
//! (kept in its original encoding when the clipboard offers PNG, JPEG, GIF, WebP
//! or BMP bytes, otherwise saved as PNG) or text, asks for the file name in a
//! small dialog and writes the file without replacing an existing one.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gdk, prelude::*};
use lcmd_core::{FsInfo, Location, Msg, Side};
use libadwaita as adw;

use crate::i18n::{Fill, gettext, ngettext};
use crate::operations::destination::show_live;
use crate::window::LcmdWindow;

/// Largest text that is pasted as a file.
const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;
/// Largest encoded image that is pasted as a file.
const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;
/// Encoded image formats kept as they are, with their file extensions.
const IMAGE_FORMATS: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("image/bmp", "bmp"),
];

/// What was found on the clipboard.
enum Content {
    Text(String),
    /// Encoded image bytes in a format we keep.
    Image {
        bytes: Vec<u8>,
        extension: &'static str,
    },
    /// A decoded image, saved as PNG.
    Texture(gdk::Texture),
}

impl Content {
    /// The stem and extension of the suggested name.
    fn default_parts(&self) -> (String, &'static str) {
        match self {
            // Translators: the suggested file name (without extension) for pasted clipboard text.
            Self::Text(_) => (gettext("Pasted text"), "txt"),
            // Translators: the suggested file name (without extension) for a pasted clipboard image.
            Self::Image { extension, .. } => (gettext("Pasted image"), extension),
            // Translators: the suggested file name (without extension) for a pasted clipboard image.
            Self::Texture(_) => (gettext("Pasted image"), "png"),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Text(text) => text.clone().into_bytes(),
            Self::Image { bytes, .. } => bytes.clone(),
            Self::Texture(texture) => texture.save_to_png_bytes().to_vec(),
        }
    }
}

/// Whether the clipboard offers something [`paste_content`] can turn into a file.
pub(crate) fn clipboard_has_content(formats: &gdk::ContentFormats) -> bool {
    formats.contains_type(gdk::Texture::static_type())
        || formats.contains_type(String::static_type())
        || IMAGE_FORMATS
            .iter()
            .any(|(mime, _)| formats.contain_mime_type(mime))
        || formats.contain_mime_type("text/plain")
        || formats.contain_mime_type("text/plain;charset=utf-8")
        || formats.contain_mime_type("text/uri-list")
}

/// `stem.extension`, or `stem (2).extension`, `stem (3).extension`, … for the
/// first name `exists` does not know.
fn suggest_name(stem: &str, extension: &str, exists: &dyn Fn(&str) -> bool) -> String {
    let first = format!("{stem}.{extension}");
    if !exists(&first) {
        return first;
    }
    (2..=u32::MAX)
        .map(|number| format!("{stem} ({number}).{extension}"))
        .find(|name| !exists(name))
        .unwrap_or(first)
}

/// Why `name` cannot be created, if the name itself says so. Whether it is
/// taken is looked up apart ([`taken`]).
fn name_problem(name: &str, info: &FsInfo) -> Option<String> {
    if name.trim().is_empty() {
        return Some(gettext("Enter a file name"));
    }
    if !crate::operations::valid_new_name(name) {
        return Some(gettext("A file name cannot contain “/” or “\\”"));
    }
    if let Err(denial) = lcmd_core::policy::check_name(name, info) {
        return Some(denial.reason);
    }
    None
}

/// Whether something has this name already (a link too).
fn taken(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn toast(window: &LcmdWindow, message: &str) {
    window.notify(crate::window::notice::Notice::new(message).high());
}

/// Reads at most `limit` bytes of `stream`; `None` when there is more.
async fn read_limited(
    stream: gio::InputStream,
    limit: usize,
) -> Result<Option<Vec<u8>>, glib::Error> {
    let mut data = Vec::new();
    loop {
        let chunk = stream
            .read_bytes_future(1024 * 1024, glib::Priority::DEFAULT)
            .await?;
        if chunk.is_empty() {
            return Ok(Some(data));
        }
        data.extend_from_slice(&chunk);
        if data.len() > limit {
            return Ok(None);
        }
    }
}

/// Why nothing was pasted.
enum ReadFailure {
    Nothing,
    TooLarge,
}

async fn read_content(clipboard: &gdk::Clipboard) -> Result<Content, ReadFailure> {
    let formats = clipboard.formats();
    if let Some((mime, extension)) = IMAGE_FORMATS
        .iter()
        .find(|(mime, _)| formats.contain_mime_type(mime))
        && let Ok((stream, _)) = clipboard
            .read_future(&[mime], glib::Priority::DEFAULT)
            .await
    {
        match read_limited(stream, MAX_IMAGE_BYTES).await {
            Ok(Some(bytes)) if !bytes.is_empty() => {
                return Ok(Content::Image { bytes, extension });
            }
            Ok(None) => return Err(ReadFailure::TooLarge),
            _ => {}
        }
    }
    if formats.contains_type(gdk::Texture::static_type()) {
        if clipboard.is_local() {
            if let Ok(Some(texture)) = clipboard.read_texture_future().await {
                return Ok(Content::Texture(texture));
            }
        } else if let Some(texture) = read_other_image(clipboard, &formats).await? {
            return Ok(Content::Texture(texture));
        }
    }
    let text = match clipboard.read_text_future().await {
        Ok(Some(text)) if !text.is_empty() => Some(text.to_string()),
        _ if formats.contain_mime_type("text/uri-list") => {
            // Only non-file links: they are text.
            match clipboard
                .read_future(&["text/uri-list"], glib::Priority::DEFAULT)
                .await
            {
                Ok((stream, _)) => match read_limited(stream, MAX_TEXT_BYTES).await {
                    Ok(Some(bytes)) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                    Ok(None) => return Err(ReadFailure::TooLarge),
                    Err(_) => None,
                },
                Err(_) => None,
            }
        }
        _ => None,
    };
    match text {
        Some(text) if text.len() > MAX_TEXT_BYTES => Err(ReadFailure::TooLarge),
        Some(text) if !text.is_empty() => Ok(Content::Text(text)),
        _ => Err(ReadFailure::Nothing),
    }
}

/// An image that another program offers in none of [`IMAGE_FORMATS`]. GTK would
/// decode it with whatever loader its bytes ask for; here it takes the way of
/// every other picture.
async fn read_other_image(
    clipboard: &gdk::Clipboard,
    formats: &gdk::ContentFormats,
) -> Result<Option<gdk::Texture>, ReadFailure> {
    let mimes = formats.mime_types();
    for mime in mimes.iter().filter(|mime| mime.starts_with("image/")) {
        let Ok((stream, _)) = clipboard
            .read_future(&[mime], glib::Priority::DEFAULT)
            .await
        else {
            continue;
        };
        match read_limited(stream, MAX_IMAGE_BYTES).await {
            Ok(Some(bytes)) => {
                if let Ok(picture) = crate::viewer::pictures::load(
                    bytes,
                    std::ffi::OsStr::new(""),
                    &lcmd_core::CancelToken::default(),
                ) {
                    return Ok(Some(picture.texture));
                }
            }
            Ok(None) => return Err(ReadFailure::TooLarge),
            Err(_) => {}
        }
    }
    Ok(None)
}

/// Paste the clipboard's text or image as a new file into `target` (by default
/// the folder of `side`'s panel), after asking for its name. Does nothing when
/// the clipboard has no supported content.
pub(crate) fn paste_content(window: &LcmdWindow, side: Side, target: Option<Location>) {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let clipboard = display.clipboard();
    if !clipboard_has_content(&clipboard.formats()) {
        return;
    }
    // Archives, read-only and virtual folders explain why they refuse.
    if window.refuse_denied_action("clipboard-paste") {
        return;
    }
    // Files can be pasted into a ZIP or TAR, but none can be created there.
    if matches!(window.location(side), Location::Archive { .. })
        && window.refuse_denied_action("new-file")
    {
        return;
    }
    let target = target.unwrap_or_else(|| window.location(side));
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let result = read_content(&clipboard).await;
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(content) => ask_name(&window, side, &target, content),
            Err(ReadFailure::TooLarge) => toast(
                &window,
                &gettext("The clipboard content is too large to paste as a file"),
            ),
            Err(ReadFailure::Nothing) => {}
        }
    });
}

fn ask_name(window: &LcmdWindow, side: Side, target: &Location, content: Content) {
    let Location::Local(directory) = target else {
        toast(
            window,
            &gettext("Content can be pasted as a file only into local folders"),
        );
        return;
    };
    let directory = directory.clone();
    let registry = window.registry();
    let looked = (target.clone(), directory.clone());
    let (stem, extension) = content.default_parts();
    // What the folder allows and the first free name are looked up off the
    // main thread: the folder may be on a computer that is off.
    crate::launch::slow_lookup::after_lookup(
        window,
        Some("paste".to_owned()),
        &gettext("Pasting…"),
        move || {
            let (target, directory) = looked;
            let info = registry.info(&target);
            let default = suggest_name(&stem, extension, &|name| taken(&directory.join(name)));
            (info, default)
        },
        move |window, (info, default)| {
            show_name_dialog(window, side, directory, content, info, &default);
        },
    );
}

/// The dialog of [`paste_content`].
fn show_name_dialog(
    window: &LcmdWindow,
    side: Side,
    directory: PathBuf,
    content: Content,
    info: FsInfo,
    default: &str,
) {
    let dialog = crate::dialogs::question_dialog::QuestionDialog::new(
        Some(&gettext("Paste as new file")),
        None,
    );
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("create", &gettext("Create")),
    ]);
    dialog.set_response_appearance("create", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("create"));
    dialog.set_close_response("cancel");

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if let Some(preview) = preview(&content) {
        body.append(&preview);
    }
    let label = gtk::Label::new(Some(&gettext("File name")));
    label.set_xalign(0.0);
    label.add_css_class("heading");
    body.append(&label);
    let entry = gtk::Entry::new();
    entry.set_text(default);
    entry.set_activates_default(true);
    entry.set_accessible_role(gtk::AccessibleRole::TextBox);
    label.set_mnemonic_widget(Some(&entry));
    body.append(&entry);
    let error = gtk::Label::new(None);
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    body.append(&error);
    dialog.set_extra_child(Some(&body));
    crate::dialogs::dialog_defaults::initial_focus(&dialog, &entry);

    watch_name(&dialog, &entry, &error, &directory, info);

    // Select the base name, so typing replaces it and keeps the extension.
    let stem_length = default.rfind('.').map_or(default.chars().count(), |dot| {
        default[..dot].chars().count()
    });
    // Once shown, after the focus has selected everything.
    let selected = std::cell::Cell::new(false);
    entry.connect_map(move |entry| {
        if !selected.replace(true) {
            let entry = entry.clone();
            glib::idle_add_local_once(move || {
                entry.grab_focus_without_selecting();
                entry.select_region(0, i32::try_from(stem_length).unwrap_or(-1));
            });
        }
    });

    let weak = window.downgrade();
    let directory_for_response = directory;
    dialog.connect_response(None, move |_, response| {
        if response != "create" {
            return;
        }
        let Some(window) = weak.upgrade() else {
            return;
        };
        let name = entry.text().to_string();
        create_file(
            &window,
            side,
            directory_for_response.clone(),
            name,
            &content,
        );
    });
    dialog.present(Some(window));
}

/// Keeps the message under the name and the Create button up to date while the
/// name is edited. Whether it is taken is looked up off the main thread.
fn watch_name(
    dialog: &crate::dialogs::question_dialog::QuestionDialog,
    entry: &gtk::Entry,
    error: &gtk::Label,
    directory: &Path,
    info: FsInfo,
) {
    let show: Rc<dyn Fn(Option<String>)> = {
        let error = error.clone();
        // Weak: the entry that calls this is in the dialog.
        let dialog = dialog.downgrade();
        let entry = entry.downgrade();
        Rc::new(move |problem: Option<String>| {
            error.set_visible(problem.is_some());
            error.set_text(problem.as_deref().unwrap_or(""));
            if let Some(entry) = entry.upgrade() {
                if problem.is_some() {
                    entry.add_css_class("error");
                } else {
                    entry.remove_css_class("error");
                }
            }
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_enabled("create", problem.is_none());
            }
        })
    };
    let busy = Rc::new(Cell::new(false));
    let validate = {
        let directory = directory.to_path_buf();
        move |entry: &gtk::Entry| {
            let problem = name_problem(&entry.text(), &info);
            let look = problem.is_none();
            show(problem);
            if !look {
                return;
            }
            let path: Rc<dyn Fn() -> Option<PathBuf>> = {
                let entry = entry.downgrade();
                let directory = directory.clone();
                let info = info.clone();
                Rc::new(move || {
                    let name = entry.upgrade()?.text();
                    name_problem(&name, &info)
                        .is_none()
                        .then(|| directory.join(name))
                })
            };
            let show = Rc::clone(&show);
            let entry = entry.downgrade();
            let taken_shown: Rc<dyn Fn(bool)> = Rc::new(move |found| {
                if found && let Some(entry) = entry.upgrade() {
                    let name = entry.text();
                    // Translators: {name} is a file name.
                    show(Some(
                        gettext("“{name}” already exists in this folder").fill(&[("name", &name)]),
                    ));
                }
            });
            show_live(Rc::clone(&busy), path, Arc::new(taken), taken_shown);
        }
    };
    validate(entry);
    entry.connect_changed(validate);
}

/// A small preview: the image with its size, or the start of the text.
fn preview(content: &Content) -> Option<gtk::Widget> {
    let (texture, text) = match content {
        Content::Text(text) => (None, Some(text)),
        Content::Texture(texture) => (Some(texture.clone()), None),
        Content::Image { bytes, .. } => (
            crate::viewer::pictures::load(
                bytes.clone(),
                std::ffi::OsStr::new(""),
                &lcmd_core::CancelToken::default(),
            )
            .ok()
            .map(|picture| picture.texture),
            None,
        ),
    };
    let container = gtk::Box::new(gtk::Orientation::Vertical, 6);
    if let Some(texture) = texture {
        let picture = gtk::Picture::for_paintable(&texture);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::ScaleDown);
        picture.set_size_request(-1, 140);
        picture.set_accessible_role(gtk::AccessibleRole::Img);
        container.append(&picture);
        // Translators: the size of a pasted image; {width} and {height} are numbers of pixels.
        let size = gtk::Label::new(Some(
            &gettext("{width} × {height} pixels")
                .fill(&[("width", &texture.width()), ("height", &texture.height())]),
        ));
        size.add_css_class("dim-label");
        container.append(&size);
    } else {
        let text = text?;
        let first = text.lines().next().unwrap_or("");
        let characters = ngettext("1 character", "{n} characters", text.chars().count() as u64);
        // Translators: preview of pasted text: {first} is its first line, {characters} a count such as "12 characters".
        let summary = gtk::Label::new(Some(
            &gettext("{first}\n{characters}")
                .fill(&[("first", &first), ("characters", &characters)]),
        ));
        summary.set_xalign(0.0);
        summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
        summary.set_lines(2);
        summary.add_css_class("dim-label");
        container.append(&summary);
    }
    Some(container.upcast())
}

fn create_file(
    window: &LcmdWindow,
    side: Side,
    directory: PathBuf,
    name: String,
    content: &Content,
) {
    let data = content.bytes();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let (dir, file) = (directory.clone(), name.clone());
        let registry = weak.upgrade().map(|window| window.registry());
        let result = gio::spawn_blocking(move || {
            let path = lcmd_core::save::create_new_file(&dir, &file, &data)?;
            let step = registry.and_then(|registry| {
                lcmd_core::undo::created_step(
                    &registry,
                    &lcmd_core::CancelToken::default(),
                    &Location::local(&path),
                )
            });
            Ok((path, step))
        })
        .await
        .unwrap_or_else(|_| Err(std::io::Error::other("the write was interrupted")));
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok((path, step)) => {
                window
                    .operations()
                    .record_step(lcmd_core::undo::Action::NewFile, step);
                // Translators: {name} is a file name.
                toast(
                    &window,
                    &gettext("Created “{name}”").fill(&[("name", &name)]),
                );
                window.dispatch(Msg::Refresh);
                if window.location(side) == Location::local(&directory) {
                    window.select_location_when_loaded(side, Location::local(path));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // Translators: {name} is a file name.
                toast(
                    &window,
                    &gettext("“{name}” already exists").fill(&[("name", &name)]),
                );
            }
            Err(error) => {
                // Translators: {name} is a file name, {error} the system's error message.
                toast(
                    &window,
                    &gettext("Could not create “{name}”: {error}")
                        .fill(&[("name", &name), ("error", &error)]),
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_the_first_free_name() {
        let taken = ["Pasted text.txt", "Pasted text (2).txt"];
        let exists = |name: &str| taken.contains(&name);
        assert_eq!(
            suggest_name("Pasted text", "txt", &|_| false),
            "Pasted text.txt"
        );
        assert_eq!(
            suggest_name("Pasted text", "txt", &exists),
            "Pasted text (3).txt"
        );
        assert_eq!(
            suggest_name("Pasted image", "png", &exists),
            "Pasted image.png"
        );
    }

    #[test]
    fn rejects_empty_invalid_and_existing_names() {
        let dir = std::env::temp_dir().join(format!("lcmd-paste-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("taken.txt"), "x").unwrap();
        let info = FsInfo::basic(lcmd_core::VfsCaps::WRITE);
        assert!(name_problem("", &info).is_some());
        assert!(name_problem("  ", &info).is_some());
        assert!(name_problem("a/b", &info).is_some());
        assert!(name_problem("..", &info).is_some());
        assert!(taken(&dir.join("taken.txt")));
        assert!(!taken(&dir.join("free.txt")));
        assert!(name_problem("free.txt", &info).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
