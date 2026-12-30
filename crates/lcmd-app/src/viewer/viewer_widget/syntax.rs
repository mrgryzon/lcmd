//! Syntax colours of the text view: the palette read from the style sheet,
//! the Pango attributes of a row and the "Syntax" choice.

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::vfs::archive::is_message_content;
use lcmd_core::viewer::ViewerLine;
use lcmd_core::viewer::ansi::strip_sgr;
use lcmd_core::viewer::syntax::{
    Family, Language, Span, TokenKind, detect, detect_json_lines, language_by_id, languages,
    without_range,
};
use libadwaita as adw;

use super::{Inner, reload_text};

use crate::i18n::{Fill, gettext};

/// Which syntax the text view uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyntaxChoice {
    /// What the file name, the `#!` line or the content type say.
    #[default]
    Auto,
    /// No colours.
    Plain,
    Language(&'static Language),
}

impl SyntaxChoice {
    /// Position in the drop-down: Auto, Plain, then the languages.
    pub(super) fn index(self) -> u32 {
        match self {
            SyntaxChoice::Auto => 0,
            SyntaxChoice::Plain => 1,
            SyntaxChoice::Language(language) => languages()
                .iter()
                .position(|candidate| candidate.id == language.id)
                .map_or(0, |position| u32::try_from(position + 2).unwrap_or(0)),
        }
    }

    pub(super) fn from_index(index: u32) -> Self {
        match index {
            0 => SyntaxChoice::Auto,
            1 => SyntaxChoice::Plain,
            other => usize::try_from(other - 2)
                .ok()
                .and_then(|position| languages().get(position))
                .map_or(SyntaxChoice::Auto, SyntaxChoice::Language),
        }
    }
}

/// The labels of the drop-down: the two special choices, then the languages.
/// The first names the language found for the file, when there is one, and
/// says when the file is too large for it to be coloured by itself
/// (`too_large`).
pub(super) fn choice_labels(detected: Option<&'static Language>, too_large: bool) -> Vec<String> {
    let auto = match detected {
        // Translators: entry of the syntax list: the format is chosen from the
        // file, which is too large to be coloured; {syntax} is the format
        // found, such as "Log file".
        Some(language) if too_large => gettext("Auto-detect ({syntax}, too large to color)")
            .fill(&[("syntax", &gettext(language.name))]),
        // Translators: entry of the syntax list: the format is chosen from the
        // file; {syntax} is the format found, such as "TOML".
        Some(language) => {
            gettext("Auto-detect ({syntax})").fill(&[("syntax", &gettext(language.name))])
        }
        None => gettext("Auto-detect"),
    };
    let mut labels = vec![auto, gettext("Plain text")];
    labels.extend(languages().iter().map(|language| gettext(language.name)));
    labels
}

/// The language of an e-mail message, when the file is one by its name, its
/// first bytes and its folder, as for opening it like a folder: files of a
/// Maildir have no extension, and their host names may look like one.
pub(super) fn detect_message(
    folder: Option<&str>,
    path: &std::path::Path,
    sample: &[u8],
) -> Option<&'static Language> {
    let name = path.file_name()?.to_string_lossy();
    is_message_content(&name, folder, sample).then(|| language_by_id("email"))?
}

/// Finds the language of a file from its name, its first bytes (a `#!` line,
/// the headers of a message) and the platform's content type.
pub(super) fn detect_language(path: &std::path::Path, sample: &[u8]) -> Option<&'static Language> {
    // The whole path: a file under `/var/log` is a log.
    let name = path.to_string_lossy();
    path.file_name()?;
    let folder = path.parent().and_then(std::path::Path::file_name);
    let folder = folder.map(|folder| folder.to_string_lossy());
    if let Some(message) = detect_message(folder.as_deref(), path, sample) {
        return Some(message);
    }
    let first = sample
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    let first = String::from_utf8_lossy(&first[..first.len().min(256)]);
    let first = strip_sgr(&first, true).0;
    let (content_type, uncertain) = gtk::gio::content_type_guess(Some(path), sample);
    let content_type = (!uncertain).then_some(content_type);
    let found = detect(&name, first.trim_end_matches('\r'), content_type.as_deref());
    // The content type of JSON lines is often that of JSON.
    match found {
        Some(language) if language.id != "json" => found,
        _ => detect_json_lines(&name, sample).or(found),
    }
}

/// The colours of the token kinds in the current style, read from probe labels
/// styled by `style.css` (`.syntax-colors .syntax-<kind>`, with `.dark` for the
/// dark style): Adwaita named colours only.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Palette {
    colors: Vec<(TokenKind, gtk::gdk::RGBA)>,
    /// The colours of a search match, which the rows are drawn with too.
    matches: [Option<gtk::gdk::RGBA>; 2],
    /// The text colour and the contrast, which a rendered document follows.
    document: (Option<gtk::gdk::RGBA>, bool),
}

impl Palette {
    pub(super) fn read() -> Self {
        let probe = gtk::Box::new(gtk::Orientation::Vertical, 0);
        probe.add_css_class("syntax-colors");
        if adw::StyleManager::default().is_dark() {
            probe.add_css_class("dark");
        }
        let colors = TokenKind::ALL
            .iter()
            .map(|&kind| {
                let label = gtk::Label::new(None);
                label.add_css_class(&format!("syntax-{}", kind.name()));
                probe.append(&label);
                (kind, label.color())
            })
            .collect();
        #[allow(deprecated)] // Named theme colors require StyleContext on GTK 4.14.
        let (matches, text) = {
            let context = probe.style_context();
            (
                ["accent_bg_color", "accent_fg_color"].map(|name| context.lookup_color(name)),
                context.lookup_color("view_fg_color"),
            )
        };
        let document = (text, adw::StyleManager::default().is_high_contrast());
        Self {
            colors,
            matches,
            document,
        }
    }

    pub(super) fn color(&self, kind: TokenKind) -> Option<gtk::gdk::RGBA> {
        self.colors
            .iter()
            .find(|(candidate, _)| *candidate == kind)
            .map(|(_, color)| *color)
    }
}

/// The attributes of a row: foreground colours for `spans`, with the part
/// under a search match (`cut`) left out, which the caller draws on top.
pub(super) fn syntax_attributes(
    attributes: &gtk::pango::AttrList,
    spans: &[Span],
    cut: Option<(u32, u32)>,
    palette: &Palette,
) {
    let spans: Cow<'_, [Span]> = match cut {
        Some((start, end)) => Cow::Owned(without_range(spans, start..end)),
        None => Cow::Borrowed(spans),
    };
    for span in spans.iter() {
        let Some(color) = palette.color(span.kind) else {
            continue;
        };
        let [red, green, blue] =
            [color.red(), color.green(), color.blue()].map(super::loading::color_channel);
        let mut foreground: gtk::pango::Attribute =
            gtk::pango::AttrColor::new_foreground(red, green, blue).into();
        foreground.set_start_index(span.start);
        foreground.set_end_index(span.end);
        attributes.insert(foreground);
        if span.kind == TokenKind::Comment {
            let mut italic: gtk::pango::Attribute =
                gtk::pango::AttrInt::new_style(gtk::pango::Style::Italic).into();
            italic.set_start_index(span.start);
            italic.set_end_index(span.end);
            attributes.insert(italic);
        }
    }
}

/// The spans of a line moved to the text the row shows: NUL bytes are shown
/// as the three-byte symbol U+2400, which shifts everything after them.
pub(super) fn display_spans(line: &ViewerLine) -> Vec<Span> {
    if !line.text.contains('\0') || line.spans.is_empty() {
        return line.spans.clone();
    }
    let nuls: Vec<usize> = line
        .text
        .bytes()
        .enumerate()
        .filter_map(|(index, byte)| (byte == 0).then_some(index))
        .collect();
    let shifted = |offset: u32| {
        let before = nuls.partition_point(|&position| position < offset as usize);
        offset.saturating_add(u32::try_from(before * 2).unwrap_or(u32::MAX))
    };
    line.spans
        .iter()
        .map(|span| Span {
            start: shifted(span.start),
            end: shifted(span.end),
            kind: span.kind,
        })
        .collect()
}

/// Whether the file is a log, whose terminal colour codes the text view
/// leaves out: by the syntax chosen by hand, else the one found, also with
/// "Plain text" or colours off.
fn is_log(inner: &Inner) -> bool {
    let language = match inner.syntax_choice.get() {
        SyntaxChoice::Language(language) => Some(language),
        SyntaxChoice::Auto | SyntaxChoice::Plain => inner.syntax_detected.get(),
    };
    language.is_some_and(|language| matches!(language.family, Family::Log | Family::JsonLines))
}

/// Whether the file is bigger than the limit for the syntax found for it,
/// which is then not used by itself; a syntax chosen by hand is.
fn too_large(inner: &Inner) -> bool {
    inner.syntax_enabled.get()
        && inner.syntax_detected.get().is_some()
        && super::unpacked::text_file(inner)
            .is_some_and(|file| file.len() > inner.syntax_limit.get())
}

/// The language the text is coloured in: nothing when colours are off or
/// "Plain text" is chosen, and no detected one for a file above the limit.
pub(super) fn effective_language(inner: &Inner) -> Option<&'static Language> {
    if !inner.syntax_enabled.get() {
        return None;
    }
    inner.file.borrow().as_ref()?;
    match inner.syntax_choice.get() {
        SyntaxChoice::Plain => None,
        SyntaxChoice::Language(language) => Some(language),
        SyntaxChoice::Auto if too_large(inner) => None,
        SyntaxChoice::Auto => inner.syntax_detected.get(),
    }
}

/// The tooltip and the accessible description of the Syntax list, which say
/// why a large file has no colours.
fn describe_list(inner: &Inner) {
    let name = gettext("Syntax highlighting (S)");
    if too_large(inner) && inner.syntax_choice.get() == SyntaxChoice::Auto {
        // Translators: tooltip and description of the syntax list; {size} is a
        // size such as "32 MiB" (the limit set in Preferences).
        let why = gettext(
            "Files larger than {size} are shown without colors. Choose a syntax here to color this one anyway.",
        )
        .fill(&[(
            "size",
            &crate::appearance::size_format::format(inner.syntax_limit.get()),
        )]);
        inner
            .syntax_list
            .set_tooltip_text(Some(&format!("{name}\n{why}")));
        inner
            .syntax_list
            .update_property(&[gtk::accessible::Property::Description(&why)]);
    } else {
        inner.syntax_list.set_tooltip_text(Some(&name));
        inner
            .syntax_list
            .reset_property(gtk::AccessibleProperty::Description);
    }
}

/// Gives the file its language and updates the Syntax list; with `reload`
/// the rows already shown are loaded again when the language changed.
pub(super) fn apply_syntax(inner: &Rc<Inner>, reload: bool) {
    let language = effective_language(inner);
    let mut changed = false;
    let formatted = inner
        .formatted
        .borrow()
        .as_ref()
        .map(|formatted| Arc::clone(&formatted.file));
    let hide_codes = is_log(inner);
    for file in [super::unpacked::text_file(inner), formatted]
        .into_iter()
        .flatten()
    {
        changed |= file.set_hide_sgr(hide_codes);
        if file.syntax().map(|language| language.id) != language.map(|language| language.id) {
            file.set_syntax(language);
            changed = true;
        }
    }
    super::formatted::update_format_kind(inner);
    super::preview::update_preview_kind(inner);
    inner.syntax_guard.set(true);
    let labels = choice_labels(inner.syntax_detected.get(), too_large(inner));
    describe_list(inner);
    // The model is replaced only when the labels changed (another file or
    // limit): replacing it while the drop-down emits its own
    // `selected` notification, that is when the user chose, crashes GTK.
    let current: Vec<String> = inner
        .syntax_list
        .model()
        .and_downcast::<gtk::StringList>()
        .map(|list| {
            (0..list.n_items())
                .filter_map(|at| list.string(at).map(Into::into))
                .collect()
        })
        .unwrap_or_default();
    if current != labels {
        inner.syntax_list.set_model(Some(&gtk::StringList::new(
            &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        )));
    }
    if inner.syntax_list.selected() != inner.syntax_choice.get().index() {
        inner
            .syntax_list
            .set_selected(inner.syntax_choice.get().index());
    }
    inner.syntax_guard.set(false);
    if changed && reload {
        reload_text(inner);
    }
}

/// The user (or a caller) chose a syntax.
pub(super) fn set_syntax_choice(inner: &Rc<Inner>, choice: SyntaxChoice) {
    if inner.syntax_choice.get() == choice {
        return;
    }
    inner.syntax_choice.set(choice);
    apply_syntax(inner, true);
}

/// Reads the colours again after a style change; true when they changed (the
/// rows shown are then loaded again with the new colours).
pub(super) fn refresh_palette(inner: &Rc<Inner>) -> bool {
    let fresh = Palette::read();
    if fresh == *inner.palette.borrow() {
        return false;
    }
    let matches_changed = fresh.matches != inner.palette.borrow().matches;
    *inner.palette.borrow_mut() = fresh;
    if matches_changed || effective_language(inner).is_some() {
        reload_text(inner);
    }
    // Documents have colours of their own too.
    inner.document.rebind();
    inner.plugins.document.rebind();
    true
}

/// The colour (16-bit channels) the current style gives a token kind, for tests.
#[cfg(test)]
pub(crate) fn palette_color(kind: TokenKind) -> Option<(u16, u16, u16)> {
    let color = Palette::read().color(kind)?;
    let [red, green, blue] =
        [color.red(), color.green(), color.blue()].map(super::loading::color_channel);
    Some((red, green, blue))
}
