//! The style sheet of a skin's values.

use std::fmt::Write as _;

use super::Shape;
use super::color::Color;
use super::images::Place;
use super::palette::Palette;

/// `@define-color` lines for the colours of `palette`, and the rules of
/// `shape`. Empty when there is nothing to change.
pub fn style_sheet(palette: &Palette, shape: Shape) -> String {
    let mut css = String::new();
    for (name, color) in &palette.colors {
        // The mark colour is not a libadwaita name; the app applies it.
        if name != "mark" {
            let _ = writeln!(css, "@define-color {name} {color};");
        }
    }
    if let Some(radius) = shape.radius {
        radius_rules(&mut css, radius);
    }
    if let Some(border) = shape.border {
        border_rules(&mut css, border);
    }
    css
}

fn radius_rules(css: &mut String, radius: u8) {
    // Larger surfaces get larger corners, as in libadwaita.
    let large = u16::from(radius) * 3 / 2;
    let _ = write!(
        css,
        "button, entry, spinbutton, modelbutton, row.activatable, tabbar tab {{ border-radius: {radius}px; }}\n\
         .linked > button, .linked > entry {{ border-radius: 0; }}\n\
         .linked > button:first-child:dir(ltr), .linked > entry:first-child:dir(ltr),\n\
         .linked > button:last-child:dir(rtl), .linked > entry:last-child:dir(rtl) \
         {{ border-radius: {radius}px 0 0 {radius}px; }}\n\
         .linked > button:last-child:dir(ltr), .linked > entry:last-child:dir(ltr),\n\
         .linked > button:first-child:dir(rtl), .linked > entry:first-child:dir(rtl) \
         {{ border-radius: 0 {radius}px {radius}px 0; }}\n\
         .linked > button:only-child, .linked > entry:only-child {{ border-radius: {radius}px; }}\n\
         button.circular {{ border-radius: 9999px; }}\n\
         button.pill {{ border-radius: 9999px; }}\n\
         .card, .boxed-list, popover > contents, toast, .command-palette {{ border-radius: {large}px; }}\n\
         .boxed-list > row:first-child {{ border-radius: {large}px {large}px 0 0; }}\n\
         .boxed-list > row:last-child {{ border-radius: 0 0 {large}px {large}px; }}\n\
         .boxed-list > row:only-child {{ border-radius: {large}px; }}\n\
         window.csd, dialog sheet, floating-sheet > sheet {{ border-radius: {large}px; }}\n\
         window.csd.maximized, window.csd.fullscreen, window.csd.tiled {{ border-radius: 0; }}\n"
    );
}

fn border_rules(css: &mut String, border: u8) {
    let _ = writeln!(
        css,
        "button:not(.flat), entry, spinbutton, .card, .boxed-list, popover > contents \
         {{ border: {border}px solid alpha(currentColor, 0.2); }}"
    );
}

/// A picture ready to be put into the style sheet.
#[derive(Clone, Debug)]
pub struct PictureCss {
    /// A `data:` URI. `None` when the program draws the picture and its veil
    /// itself: the sheet then only paints the color under them.
    pub uri: Option<String>,
    pub place: Place,
    /// The strength of the veil over it, 0 to 1.
    pub veil: f64,
}

/// A picture of a button: the whole, whose edges and corners are drawn, and
/// the part inside the edges, which GTK's `border-image` leaves out.
#[derive(Clone, Debug)]
pub struct StateCss {
    pub whole: String,
    pub inside: String,
}

/// The pictures of buttons.
#[derive(Clone, Debug)]
pub struct ButtonCss {
    pub normal: StateCss,
    pub hover: Option<StateCss>,
    pub pressed: Option<StateCss>,
    pub edges: u8,
    /// The text color that reads on them.
    pub text: Color,
}

#[derive(Clone, Debug, Default)]
pub struct Pictures {
    pub window: Option<PictureCss>,
    pub headerbar: Option<PictureCss>,
    pub file_list: Option<PictureCss>,
    pub button: Option<ButtonCss>,
    /// The program draws the picture of `window` behind its main window
    /// (class [`MAIN_WINDOW_CLASS`]); the other windows keep the sheet's.
    pub window_drawn: bool,
}

/// The class of the widget behind the file lists of a panel.
pub const FILE_LIST_CLASS: &str = "lcmd-file-list";
/// The class of the main window.
pub const MAIN_WINDOW_CLASS: &str = "lcmd-main-window";
/// The focus of a button while buttons have pictures, loaded with the rules
/// that show a state: the accent may be the color of the picture's border, so
/// the outline takes the text color, which reads on the picture, and lies
/// inside it.
pub const BUTTON_FOCUS_RULES: &str =
    "button:focus-visible { outline: 2px solid currentColor; outline-offset: -4px; }";

/// The classes of the toolbar and of the function-key bar.
pub const TOOLBAR_CLASS: &str = "lcmd-toolbar";
pub const FUNCTION_KEYS_CLASS: &str = "lcmd-function-keys";

/// Whether a rule of the style sheet `sheet` is for a widget named by one of
/// `names` (an element like `window` or a class like `.background`) itself,
/// not for something inside it.
#[must_use]
pub fn restyles(sheet: &str, names: &[&str]) -> bool {
    let mut plain = String::with_capacity(sheet.len());
    let mut rest = sheet;
    while let Some((before, comment)) = rest.split_once("/*") {
        plain.push_str(before);
        rest = comment.split_once("*/").map_or("", |(_, after)| after);
    }
    plain.push_str(rest);
    let mut pieces: Vec<&str> = plain.split('{').collect();
    // What follows the last brace starts no rule.
    pieces.pop();
    let ident = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    pieces
        .iter()
        .filter_map(|piece| piece.rsplit(['}', ';']).next())
        .flat_map(|selectors| selectors.split(','))
        .filter_map(|selector| {
            selector
                .split(|c: char| c.is_whitespace() || matches!(c, '>' | '+' | '~'))
                .rfind(|part| !part.is_empty())
        })
        .any(|compound| {
            names.iter().any(|name| {
                compound.match_indices(name).any(|(at, _)| {
                    // A name of an element starts the compound.
                    (name.starts_with('.') || at == 0)
                        && !compound[at + name.len()..].starts_with(ident)
                })
            })
        })
}

/// A background of `picture` under a veil of the named color `under`.
fn background(css: &mut String, selector: &str, under: &str, picture: &PictureCss) {
    let Some(uri) = &picture.uri else {
        let _ = writeln!(
            css,
            "{selector} {{ background-color: @{under}; background-image: none; }}"
        );
        return;
    };
    let (size, repeat, position) = match picture.place {
        Place::Cover => ("cover", "no-repeat", "center"),
        Place::Tile => ("auto", "repeat", "left top"),
        Place::TopLeft => ("auto", "no-repeat", "left top"),
        Place::TopRight => ("auto", "no-repeat", "right top"),
        Place::BottomLeft => ("auto", "no-repeat", "left bottom"),
        Place::BottomRight => ("auto", "no-repeat", "right bottom"),
    };
    let veil = format!("alpha(@{under}, {:.2})", picture.veil);
    let _ = writeln!(
        css,
        "{selector} {{ background-color: @{under}; \
         background-image: linear-gradient({veil}, {veil}), url(\"{uri}\"); \
         background-size: auto, {size}; background-repeat: repeat, {repeat}; \
         background-position: left top, {position}; }}"
    );
}

/// The rules of the pictures of a skin. They only paint: nothing changes its
/// size or takes the pointer.
pub fn picture_rules(css: &mut String, pictures: &Pictures) {
    if let Some(picture) = &pictures.window {
        background(css, "window.background", "window_bg_color", picture);
        if pictures.window_drawn {
            let _ = writeln!(
                css,
                "window.background.{MAIN_WINDOW_CLASS} {{ background-image: none; }}"
            );
        }
    }
    if let Some(picture) = &pictures.headerbar {
        background(css, "headerbar", "headerbar_bg_color", picture);
    }
    if let Some(picture) = &pictures.file_list {
        let list = format!(".{FILE_LIST_CLASS}");
        background(css, &list, "view_bg_color", picture);
        let _ = writeln!(
            css,
            "{list} scrolledwindow, {list} columnview, {list} columnview.view, \
             {list} listview, {list} listview.view, {list} gridview, {list} gridview.view, \
             {list} list {{ background-color: transparent; background-image: none; }}\n\
             {list} columnview > header {{ background-color: @view_bg_color; }}"
        );
    }
    if let Some(button) = &pictures.button {
        button_rules(css, button);
    }
}

/// The buttons that are not ordinary: flat and round ones, the suggested and
/// destructive ones, links, color buttons, the two of a spin button and those
/// of the window.
const ORDINARY: &str = "button:not(.flat):not(.circular):not(.suggested-action)\
                        :not(.destructive-action):not(.link):not(.color):not(.up):not(.down)\
                        :not(.close):not(.minimize):not(.maximize)";

/// Ordinary buttons, the toolbar and the function keys. The others keep their
/// look, which says what they are.
fn button_rules(css: &mut String, button: &ButtonCss) {
    let bars = [
        format!(".{TOOLBAR_CLASS} > button"),
        format!(".{TOOLBAR_CLASS} > menubutton > button"),
        format!(".{FUNCTION_KEYS_CLASS} > button"),
    ];
    let all = |state: &str| {
        std::iter::once(format!("{ORDINARY}{state}"))
            .chain(bars.iter().map(|bar| format!("{bar}{state}")))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let edges = button.edges;
    let both = u16::from(edges) * 2;
    let source = |state: &StateCss| {
        format!(
            "border-image-source: url(\"{}\"); background-image: url(\"{}\");",
            state.whole, state.inside
        )
    };
    let _ = writeln!(
        css,
        "{} {{ {} border-image-slice: {edges}; border-image-width: {edges}px; \
         border-image-repeat: stretch; background-color: transparent; \
         background-repeat: no-repeat; background-origin: border-box; \
         background-position: {edges}px {edges}px; \
         background-size: calc(100% - {both}px) calc(100% - {both}px); \
         box-shadow: none; border-color: transparent; color: {}; }}",
        all(""),
        source(&button.normal),
        button.text
    );
    let hover = button
        .hover
        .as_ref()
        .map_or_else(|| "filter: brightness(1.12);".to_owned(), source);
    let _ = writeln!(css, "{} {{ {hover} }}", all(":hover"));
    let pressed = button
        .pressed
        .as_ref()
        .map_or_else(|| "filter: brightness(0.85);".to_owned(), source);
    for state in [":active", ":checked"] {
        let _ = writeln!(css, "{} {{ {pressed} }}", all(state));
    }
    let _ = writeln!(css, "{} {{ filter: opacity(0.5); }}", all(":disabled"));
    // Column headers carry no class to leave them out by.
    let header = ["", ":hover", ":active"]
        .map(|state| format!("columnview > header > {ORDINARY}{state}"))
        .join(", ");
    let _ = writeln!(
        css,
        "{header} {{ border-image-source: none; background-image: none; filter: none; \
         color: alpha(@view_fg_color, 0.8); }}"
    );
}
