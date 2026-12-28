//! The `[images]` of a skin: which file goes where.

use std::collections::BTreeMap;

use super::Mode;
use super::picture::Picture;

/// The widest unstretched edge of a button picture, in pixels.
pub const MAX_EDGES: u8 = 64;
/// The edge of a button picture without `button_edges`.
pub const DEFAULT_EDGES: u8 = 6;
/// The veils without a `…_veil` key: over the picture of the file lists, and
/// over those of the window and the header bar.
pub const DEFAULT_LIST_VEIL: f64 = 0.8;
pub const DEFAULT_VEIL: f64 = 0.6;

/// A fixed place for a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Slot {
    Window,
    Headerbar,
    FileList,
    Button,
    ButtonHover,
    ButtonPressed,
}

impl Slot {
    pub const ALL: [Self; 6] = [
        Self::Window,
        Self::Headerbar,
        Self::FileList,
        Self::Button,
        Self::ButtonHover,
        Self::ButtonPressed,
    ];

    /// The key of the strength of the veil over it; none for buttons.
    pub fn veil_key(self) -> Option<&'static str> {
        match self {
            Self::Window => Some("window_veil"),
            Self::Headerbar => Some("headerbar_veil"),
            Self::FileList => Some("file_list_veil"),
            Self::Button | Self::ButtonHover | Self::ButtonPressed => None,
        }
    }

    pub fn default_veil(self) -> f64 {
        if self == Self::FileList {
            DEFAULT_LIST_VEIL
        } else {
            DEFAULT_VEIL
        }
    }

    /// Its key in `[images]`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Headerbar => "headerbar",
            Self::FileList => "file_list",
            Self::Button => "button",
            Self::ButtonHover => "button_hover",
            Self::ButtonPressed => "button_pressed",
        }
    }

    /// Whether it is stretched over a button rather than placed.
    pub fn is_button(self) -> bool {
        matches!(self, Self::Button | Self::ButtonHover | Self::ButtonPressed)
    }
}

/// How a picture behind something is placed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// Scaled to cover the whole area.
    #[default]
    Cover,
    Tile,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Place {
    pub const ALL: [Self; 6] = [
        Self::Cover,
        Self::Tile,
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Tile => "tile",
            Self::TopLeft => "top-left",
            Self::TopRight => "top-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomRight => "bottom-right",
        }
    }
}

/// A picture as `skin.toml` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PictureRef {
    /// A path relative to the skin's folder.
    pub file: String,
    pub place: Place,
}

/// What `[images]` says for one of light and dark.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModeImages {
    pub files: BTreeMap<Slot, PictureRef>,
    /// The strength of the surface's color over the picture behind it, 0 to
    /// 1.
    pub veils: BTreeMap<Slot, f64>,
    pub edges: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Images {
    pub light: ModeImages,
    pub dark: ModeImages,
}

impl Images {
    pub fn mode(&self, mode: Mode) -> &ModeImages {
        mode.pick(&self.light, &self.dark)
    }

    pub(super) fn apply(&mut self, over: &Self) {
        for (lower, upper) in [(&mut self.light, &over.light), (&mut self.dark, &over.dark)] {
            lower.files.extend(upper.files.clone());
            lower.veils.extend(upper.veils.clone());
            lower.edges = upper.edges.or(lower.edges);
        }
    }
}

/// A picture that was read and checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub picture: Picture,
    pub place: Place,
    /// The file, as shown in messages.
    pub name: String,
}
