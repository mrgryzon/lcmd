//! The pictures of a skin, made ready for its style sheet: decoded once,
//! scaled to a sensible size, handed to the toolkit as `data:` URIs (so that
//! what was checked is what is drawn, and nothing is read by a path), with the
//! veil and the button text color computed from what they show.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::appearance::skin::{
    Color, Loaded, Mode, Place, Placed, Slot,
    css::{ButtonCss, PictureCss, Pictures, StateCss},
    images::DEFAULT_EDGES,
    palette::{Palette, adwaita_surface, adwaita_text},
    picture::{Kind, Picture},
    veil::{Surface, extremes, minimum_veil},
};
use lcmd_core::image::PictureFormat;

use crate::appearance::cover_picture::Cover;
use crate::i18n::{Fill, gettext};
use crate::viewer::pictures::door;

/// The longest side a picture is drawn from; larger ones are scaled down once.
const MAX_DRAWN_SIDE: usize = 2560;
/// The cursor row is filled with the accent this strongly, over the veil.
const CURSOR_TINT: u8 = 64;

/// A decoded picture.
pub(super) struct Prepared {
    /// Keeps the key of the cache alive.
    _data: Arc<[u8]>,
    uri: String,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// Straight alpha.
    pub rgba: glib::Bytes,
}

impl Prepared {
    /// The part inside `edge` pixels, as a picture of its own.
    fn inside(&self, edge: usize) -> String {
        let (width, height) = (
            self.width.saturating_sub(2 * edge).max(1),
            self.height.saturating_sub(2 * edge).max(1),
        );
        let data: Vec<u8> = (edge..edge + height)
            .flat_map(|row| {
                let at = row * self.stride + edge * 4;
                self.rgba[at..at + width * 4].iter().copied()
            })
            .collect();
        data_uri(Kind::Png, &png(&data, width, height))
    }

    /// The lightest and darkest areas, without `edge` pixels around.
    fn samples(&self, edge: usize) -> Vec<Color> {
        let region = (
            edge,
            edge,
            self.width.saturating_sub(edge),
            self.height.saturating_sub(edge),
        );
        extremes(&self.rgba, self.stride, region)
    }
}

thread_local! {
    static CACHE: RefCell<BTreeMap<usize, std::rc::Rc<Prepared>>> = RefCell::default();
}

/// Forgets the pictures `loaded` does not have.
pub(super) fn keep(loaded: &Loaded) {
    CACHE.with(|cache| {
        cache.borrow_mut().retain(|key, _| {
            loaded
                .pictures
                .values()
                .any(|placed| key_of(&placed.picture) == *key)
        });
    });
}

fn key_of(picture: &Picture) -> usize {
    picture.data.as_ptr() as usize
}

fn data_uri(kind: Kind, data: &[u8]) -> String {
    format!("data:{};base64,{}", kind.mime(), glib::base64_encode(data))
}

fn decode(picture: &Picture) -> Result<Prepared, glib::Error> {
    let format = match picture.kind {
        Kind::Png => PictureFormat::Png,
        Kind::Jpeg => PictureFormat::Jpeg,
        Kind::Svg => PictureFormat::Svg,
    };
    let texture = door::texture(picture.data.to_vec(), Some(format))?;
    let mut downloader = gtk::gdk::TextureDownloader::new(&texture);
    downloader.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
    let (rgba, stride) = downloader.download_bytes();
    let width = texture.width().unsigned_abs() as usize;
    let height = texture.height().unsigned_abs() as usize;
    let longest = width.max(height);
    if longest <= MAX_DRAWN_SIDE {
        return Ok(Prepared {
            _data: picture.data.clone(),
            uri: data_uri(picture.kind, &picture.data),
            width,
            height,
            stride,
            rgba,
        });
    }
    let smaller = |side: usize| (side * MAX_DRAWN_SIDE / longest).max(1);
    let (new_width, new_height) = (smaller(width), smaller(height));
    let scaled = glib::Bytes::from_owned(scale_down(
        &rgba,
        (width, height, stride),
        (new_width, new_height),
    ));
    let png = png(&scaled, new_width, new_height);
    Ok(Prepared {
        _data: picture.data.clone(),
        uri: data_uri(Kind::Png, &png),
        width: new_width,
        height: new_height,
        stride: new_width * 4,
        rgba: scaled,
    })
}

/// RGBA pixels with straight alpha as a PNG.
fn png(rgba: &[u8], width: usize, height: usize) -> glib::Bytes {
    let side = |value: usize| i32::try_from(value).unwrap_or(i32::MAX);
    gtk::gdk::MemoryTexture::new(
        side(width),
        side(height),
        gtk::gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from(rgba),
        width * 4,
    )
    .save_to_png_bytes()
}

/// Averages the pixels that fall on each new one.
fn scale_down(
    rgba: &[u8],
    (width, height, stride): (usize, usize, usize),
    (new_width, new_height): (usize, usize),
) -> Vec<u8> {
    let mut out = Vec::with_capacity(new_width * new_height * 4);
    for y in 0..new_height {
        let rows = y * height / new_height..((y + 1) * height / new_height).max(1);
        for x in 0..new_width {
            let columns = x * width / new_width..((x + 1) * width / new_width).max(1);
            let mut sum = [0_usize; 4];
            let count = rows.len() * columns.len();
            for row in rows.clone() {
                for column in columns.clone() {
                    let at = row * stride + column * 4;
                    let alpha = usize::from(rgba[at + 3]);
                    for channel in 0..3 {
                        sum[channel] += usize::from(rgba[at + channel]) * alpha;
                    }
                    sum[3] += alpha;
                }
            }
            for channel in 0..3 {
                let value = sum[channel].checked_div(sum[3]).unwrap_or(0);
                out.push(u8::try_from(value).unwrap_or(u8::MAX));
            }
            out.push(u8::try_from(sum[3] / count.max(1)).unwrap_or(u8::MAX));
        }
    }
    out
}

fn prepared(placed: &Placed, messages: &mut Vec<String>) -> Option<std::rc::Rc<Prepared>> {
    let key = key_of(&placed.picture);
    if let Some(known) = CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return Some(known);
    }
    match decode(&placed.picture) {
        Ok(prepared) => {
            let prepared = std::rc::Rc::new(prepared);
            CACHE.with(|cache| cache.borrow_mut().insert(key, prepared.clone()));
            Some(prepared)
        }
        Err(error) => {
            messages.push(
                gettext("{file} is not used: {reason}.")
                    .fill(&[("file", &placed.name), ("reason", &error.message())]),
            );
            None
        }
    }
}

/// The colors text has on what the pictures lie behind.
pub(super) struct Colors<'a> {
    pub mode: Mode,
    pub palette: &'a Palette,
    /// The color of marked names, and whether the user chose it.
    pub mark: Color,
    pub mark_chosen: bool,
    pub accent: Color,
    /// The accent the skin itself sets, whatever the user or the system chose.
    pub skin_accent: Option<Color>,
}

impl Colors<'_> {
    fn background(&self, surface: &str) -> Color {
        self.palette
            .get(&format!("{surface}_bg_color"))
            .unwrap_or_else(|| adwaita_surface(self.mode, surface))
    }

    fn text(&self, surface: &str) -> Color {
        self.palette
            .get(&format!("{surface}_fg_color"))
            .unwrap_or_else(|| adwaita_text(self.mode))
    }
}

/// What the pictures of a skin ask of one of light and dark.
pub(super) struct Styled {
    pub pictures: Pictures,
    /// The pictures of the window and of the file lists when they are placed
    /// as `cover`, which the program can draw itself (see `cover_picture`).
    pub window_cover: Option<Cover>,
    pub list_cover: Option<Cover>,
    /// The color of marked names that reads on the veiled picture, when it is
    /// not the one the skin or the theme gives.
    pub mark: Option<Color>,
    /// What the author should know.
    pub messages: Vec<String>,
}

pub(super) fn pictures(loaded: &Loaded, colors: &Colors<'_>) -> Styled {
    let mut messages = Vec::new();
    let images = loaded.skin.images.mode(colors.mode);
    let get = |slot| loaded.pictures.get(&(colors.mode, slot));
    let plain = |surface: &str| Surface {
        background: colors.background(surface),
        tint: None,
    };
    // The veil asked for, raised until `texts` read on the picture. Its author
    // hears of it only when `own`, the texts in the skin's own colors, need it:
    // an accent or mark color the user chose is not a problem in the skin.
    let mut behind = |slot: Slot, texts: &[(Surface, Color)], own: &[(Surface, Color)]| {
        let placed = get(slot)?;
        let prepared = prepared(placed, &mut messages)?;
        let samples = prepared.samples(0);
        // Color that fails without any picture is not the picture's fault.
        let least = |texts: &[(Surface, Color)]| {
            texts
                .iter()
                .filter_map(|&(surface, text)| minimum_veil(&samples, surface, text))
                .fold(0.0, f64::max)
        };
        let needed = least(texts);
        let written = images.veils.get(&slot).copied();
        let asked = written.unwrap_or_else(|| slot.default_veil());
        if written.is_some() && least(own) > asked {
            messages.push(
                // Translators: {file} is a picture of a skin, {key} a name in
                // skin.toml, {old} and {new} are numbers from 0 to 1.
                gettext("{file}: text would be hard to read with {key} = {old}; {new} is used.")
                    .fill(&[
                        ("file", &placed.name),
                        ("key", &slot.veil_key().unwrap_or_default()),
                        ("old", &format!("{asked:.2}")),
                        ("new", &format!("{needed:.2}")),
                    ]),
            );
        }
        let picture = PictureCss {
            uri: Some(prepared.uri.clone()),
            place: placed.place,
            veil: needed.max(asked),
        };
        Some((picture, samples))
    };
    let texts = [(plain("window"), colors.text("window"))];
    let window = behind(Slot::Window, &texts, &texts);
    let texts = [(plain("headerbar"), colors.text("headerbar"))];
    let headerbar = behind(Slot::Headerbar, &texts, &texts);
    let view = plain("view");
    let text = colors.text("view");
    let cursor = |accent: Color| Surface {
        tint: Some(Color {
            alpha: CURSOR_TINT,
            ..accent
        }),
        ..view
    };
    let mut own = vec![(view, text)];
    own.extend(colors.skin_accent.map(|accent| (cursor(accent), text)));
    let mut texts = vec![(view, text), (cursor(colors.accent), text)];
    // A color the user chose stays; one of the skin's is corrected instead,
    // so that it does not cost the picture.
    if colors.mark_chosen {
        texts.push((view, colors.mark));
    }
    let file_list = behind(Slot::FileList, &texts, &own);
    let mark = file_list.as_ref().and_then(|(picture, samples)| {
        let under: Vec<Color> = samples
            .iter()
            .map(|sample| {
                sample
                    .over(view.background)
                    .mix(view.background, picture.veil)
            })
            .chain([view.background])
            .collect();
        let readable = colors.mark.readable_on(&under);
        (!colors.mark_chosen && readable != colors.mark).then_some(readable)
    });
    let mut cover = |slot, found: &Option<(PictureCss, Vec<Color>)>| {
        let (picture, _) = found.as_ref()?;
        (picture.place == Place::Cover).then_some(Cover {
            picture: prepared(get(slot)?, &mut messages)?,
            veil: picture.veil,
        })
    };
    let window_cover = cover(Slot::Window, &window);
    let list_cover = cover(Slot::FileList, &file_list);
    let button = button(loaded, colors, &mut messages);
    let picture = |found: Option<(PictureCss, Vec<Color>)>| found.map(|found| found.0);
    Styled {
        pictures: Pictures {
            window: picture(window),
            headerbar: picture(headerbar),
            file_list: picture(file_list),
            button,
            window_drawn: false,
        },
        window_cover,
        list_cover,
        mark,
        messages,
    }
}

fn button(loaded: &Loaded, colors: &Colors<'_>, messages: &mut Vec<String>) -> Option<ButtonCss> {
    let edges = loaded
        .skin
        .images
        .mode(colors.mode)
        .edges
        .unwrap_or(DEFAULT_EDGES);
    let get = |slot| loaded.pictures.get(&(colors.mode, slot));
    let normal = get(Slot::Button)?;
    let name = &normal.name;
    // Something is left inside the edges.
    let edges = u32::from(edges)
        .min(normal.picture.width.saturating_sub(1) / 2)
        .min(normal.picture.height.saturating_sub(1) / 2);
    let edges = u8::try_from(edges).unwrap_or(u8::MAX);
    let window = colors.background("window");
    let mut under = Vec::new();
    let mut state = |slot| {
        let prepared = prepared(get(slot)?, messages)?;
        // The text lies on the part inside the edges.
        let inside = usize::from(edges)
            .min(prepared.width.saturating_sub(1) / 2)
            .min(prepared.height.saturating_sub(1) / 2);
        under.extend(
            prepared
                .samples(inside)
                .iter()
                .map(|sample| sample.over(window)),
        );
        Some(StateCss {
            whole: prepared.uri.clone(),
            inside: prepared.inside(inside),
        })
    };
    let normal = state(Slot::Button)?;
    let hover = state(Slot::ButtonHover);
    let pressed = state(Slot::ButtonPressed);
    let text = colors.text("window").readable_on(&under);
    if !text.is_readable_on(&under) {
        messages.push(
            // Translators: {file} is a picture for the buttons of a skin.
            gettext("{file} is not used: no text color can be read on it.")
                .fill(&[("file", &name)]),
        );
        return None;
    }
    Some(ButtonCss {
        normal,
        hover,
        pressed,
        edges,
        text,
    })
}
