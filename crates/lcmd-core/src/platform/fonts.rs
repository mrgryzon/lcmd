//! Font settings helpers that do not need a toolkit: the stored font struct and the sans/serif/monospace classification used by
//! the font picker.
//!
//! # Classification heuristic
//!
//! Pango and GTK do not say whether a family is serif, and fontconfig is not
//! reachable from the vendored crates, so [`classify`] decides from the family
//! name (the toolkit supplies `is_monospace`):
//!
//! 1. `is_monospace` (or a name word such as "Mono", "Monospace", "Courier")
//!    gives [`FontCategory::Monospace`].
//! 2. A name containing "sans" (Sans, Sans Serif, Noto Sans, Source Sans...)
//!    is [`FontCategory::Sans`].
//! 3. A name containing "serif", or a word of a list of well-known serif
//!    families (Times, Georgia, Garamond, Cambria, Palatino, Charter,
//!    Merriweather, ...), is [`FontCategory::Serif`].
//! 4. Everything else is sans-serif.

/// Smallest and largest size, in points, the picker offers.
pub const MIN_SIZE: f64 = 4.0;
pub const MAX_SIZE: f64 = 96.0;

/// The stored family of a font setting that says "System default" against a
/// skin's font. No font is named like this (`system-ui` is the virtual family).
pub const SYSTEM_FAMILY: &str = "system";

/// Generic families every system maps through fontconfig.
pub const GENERIC_FAMILIES: [&str; 3] = ["Sans", "Serif", "Monospace"];

use serde::{Deserialize, Serialize};

use crate::i18n::gettext;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontCategory {
    Sans,
    Serif,
    Monospace,
}

/// A font setting: a family and an optional size in points. An empty family
/// follows the system (the desktop or system monospace font); in the
/// appearance settings it means "From the skin", and
/// [`SYSTEM_FAMILY`] says "System default" against the skin. A size without a
/// family changes the size of that font only.
///
/// Stored as `{ family = "DejaVu Serif", size = 11.0 }` (size omitted when the
/// setting only picks a family). A plain string, as a pre-release version
/// wrote, is still accepted on load: empty is the system default and any other
/// text is a family without size.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FontSpec {
    pub family: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
}

impl<'de> Deserialize<'de> for FontSpec {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Text(String),
            Table {
                #[serde(default)]
                family: String,
                #[serde(default)]
                size: Option<f64>,
            },
        }
        Ok(match Repr::deserialize(deserializer)? {
            Repr::Text(family) => Self {
                family: family.trim().to_owned(),
                size: None,
            },
            Repr::Table { family, size } => Self {
                family: family.trim().to_owned(),
                size,
            },
        }
        .sanitized())
    }
}

impl FontSpec {
    pub fn new(family: impl Into<String>, size: Option<f64>) -> Self {
        Self {
            family: family.into(),
            size,
        }
        .sanitized()
    }

    /// Whether the setting follows the system font; it may still have a size.
    pub fn is_system_default(&self) -> bool {
        self.family.trim().is_empty()
    }

    /// Whether a family was picked, not "From the skin" or "System default".
    pub fn has_own_family(&self) -> bool {
        !self.is_system_default() && !self.is_explicit_system()
    }

    /// Whether the setting changes nothing: neither a family nor a size.
    pub fn is_unset(&self) -> bool {
        self.is_system_default() && self.size.is_none()
    }

    /// "System default" chosen over a skin's font. Stored as the family
    /// [`SYSTEM_FAMILY`]; an empty family means "From the skin".
    pub fn system() -> Self {
        Self {
            family: SYSTEM_FAMILY.to_owned(),
            size: None,
        }
    }

    pub fn is_explicit_system(&self) -> bool {
        self.family == SYSTEM_FAMILY
    }

    /// A size is kept finite and in range.
    fn sanitized(mut self) -> Self {
        self.size = self
            .size
            .filter(|size| size.is_finite() && *size > 0.0)
            .map(|size| size.clamp(MIN_SIZE, MAX_SIZE));
        self
    }

    /// Human-readable form: `"System default"`, `"Serif"` or `"DejaVu Serif 11"`.
    pub fn label(&self) -> String {
        if self.is_system_default() || self.is_explicit_system() {
            return gettext("System default");
        }
        match self.size {
            Some(size) if size.fract().abs() < 0.05 => format!("{} {}", self.family, size.round()),
            Some(size) => format!("{} {size:.1}", self.family),
            None => self.family.clone(),
        }
    }

    /// The family with the fallbacks of the system, for Pango: a list joined
    /// by commas. See [`fallback_families`].
    pub fn family_list(&self, monospace: bool) -> String {
        self.families(monospace).join(",")
    }

    fn families(&self, monospace: bool) -> Vec<&str> {
        let mut families = vec![self.family.as_str()];
        for &fallback in fallback_families(monospace, cfg!(windows)) {
            if !fallback.eq_ignore_ascii_case(&self.family) {
                families.push(fallback);
            }
        }
        families
    }

    /// CSS declarations (`font-family` if a family is chosen and `font-size` if
    /// a size is); empty for the system default. `monospace` says that the text is in a fixed-width font,
    /// which decides the fallbacks.
    pub fn css_declarations(&self, monospace: bool) -> String {
        let mut declarations = Vec::new();
        if !self.is_system_default() {
            let families: Vec<String> = self
                .families(monospace)
                .into_iter()
                .map(|family| {
                    let family = family.replace('\\', "\\\\").replace('"', "\\\"");
                    format!("\"{family}\"")
                })
                .collect();
            declarations.push(format!("font-family: {};", families.join(", ")));
        }
        if let Some(size) = self.size {
            declarations.push(format!("font-size: {size}pt;"));
        }
        declarations.join(" ")
    }
}

/// The families to try after a chosen one, for characters it does not have.
///
/// Fontconfig finds a font for those by itself. Pango on Windows does so only
/// for the generic names and a few others: with a family such as "Cascadia
/// Mono" alone, Chinese, Japanese, Arabic and Hebrew show as boxes. Its list
/// for "monospace" lacks Korean, which the one for "Segoe UI" has.
pub fn fallback_families(monospace: bool, windows: bool) -> &'static [&'static str] {
    match (windows, monospace) {
        (false, _) => &[],
        (true, true) => &["monospace", "Segoe UI"],
        (true, false) => &["Segoe UI"],
    }
}

const SERIF_WORDS: &[&str] = &[
    "times",
    "georgia",
    "garamond",
    "cambria",
    "caladea",
    "palatino",
    "charter",
    "merriweather",
    "bookman",
    "baskerville",
    "caslon",
    "didot",
    "bodoni",
    "minion",
    "constantia",
    "antiqua",
    "playfair",
    "lora",
    "crimson",
    "cormorant",
    "gentium",
    "charis",
    "roman",
    "tinos",
    "cardo",
    "spectral",
    "literata",
    "utopia",
    "libertinus",
    "stix",
    "math",
    "c059",
    "p052",
    "cantarell-serif",
];

const MONO_WORDS: &[&str] = &["mono", "monospace", "courier", "consolas", "menlo"];

fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Classifies a font family by name; `is_monospace` comes from the toolkit.
pub fn classify(family: &str, is_monospace: bool) -> FontCategory {
    let lower = family.to_lowercase();
    let words = words(family);
    if is_monospace || words.iter().any(|word| MONO_WORDS.contains(&word.as_str())) {
        return FontCategory::Monospace;
    }
    if lower.contains("sans") {
        return FontCategory::Sans;
    }
    if lower.contains("serif")
        || words
            .iter()
            .any(|word| SERIF_WORDS.contains(&word.as_str()))
    {
        return FontCategory::Serif;
    }
    FontCategory::Sans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_by_name_and_monospace_flag() {
        let cases = [
            ("DejaVu Sans Mono", true, FontCategory::Monospace),
            ("Some Odd Face", true, FontCategory::Monospace),
            ("Fira Mono", false, FontCategory::Monospace),
            ("Courier New", false, FontCategory::Monospace),
            ("DejaVu Serif", false, FontCategory::Serif),
            ("Noto Serif CJK JP", false, FontCategory::Serif),
            ("Liberation Serif", false, FontCategory::Serif),
            ("Serif", false, FontCategory::Serif),
            ("Times New Roman", false, FontCategory::Serif),
            ("Georgia", false, FontCategory::Serif),
            ("EB Garamond", false, FontCategory::Serif),
            ("Bitstream Charter", false, FontCategory::Serif),
            ("Merriweather", false, FontCategory::Serif),
            ("Palatino Linotype", false, FontCategory::Serif),
            ("Sans Serif", false, FontCategory::Sans),
            ("Noto Sans", false, FontCategory::Sans),
            ("Source Sans 3", false, FontCategory::Sans),
            ("DejaVu Sans", false, FontCategory::Sans),
            ("Inter", false, FontCategory::Sans),
            ("Cantarell", false, FontCategory::Sans),
            ("Century Gothic", false, FontCategory::Sans),
            ("Floral Display", false, FontCategory::Sans),
            ("DejaVu Math TeX Gyre", false, FontCategory::Serif),
            ("Monospace", false, FontCategory::Monospace),
        ];
        for (family, mono, expected) in cases {
            assert_eq!(classify(family, mono), expected, "{family}");
        }
    }

    #[test]
    fn struct_round_trips_through_toml() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Holder {
            font: FontSpec,
        }
        for spec in [
            FontSpec::default(),
            FontSpec::new("Source Sans 3", None),
            FontSpec::new("Source Sans 3", Some(11.0)),
            FontSpec::new("DejaVu Sans Mono", Some(10.5)),
            FontSpec::new("", Some(13.0)),
        ] {
            let text = toml::to_string(&Holder { font: spec.clone() }).unwrap();
            let back: Holder = toml::from_str(&text).unwrap();
            assert_eq!(back.font, spec, "{text}");
        }
        let text = toml::to_string(&Holder {
            font: FontSpec::new("Inter", Some(11.0)),
        })
        .unwrap();
        assert!(
            text.contains("family = \"Inter\"") && text.contains("size = 11.0"),
            "{text}"
        );
        let text = toml::to_string(&Holder {
            font: FontSpec::new("Serif", None),
        })
        .unwrap();
        assert!(!text.contains("size"), "{text}");
    }

    #[test]
    fn legacy_string_and_bad_values_load() {
        #[derive(Deserialize)]
        struct Holder {
            font: FontSpec,
        }
        let load = |text: &str| toml::from_str::<Holder>(text).unwrap().font;
        assert!(load("font = ''").is_system_default());
        assert_eq!(load("font = 'Inter'"), FontSpec::new("Inter", None));
        assert!(load("font = {}").is_system_default());
        assert_eq!(
            load("font = { family = 'Inter', size = 500.0 }").size,
            Some(MAX_SIZE)
        );
        assert_eq!(load("font = { family = 'Inter', size = -3.0 }").size, None);
        let size_only = load("font = { family = '', size = 12.0 }");
        assert!(size_only.is_system_default() && !size_only.is_unset());
        assert_eq!(size_only.size, Some(12.0));
    }

    #[test]
    fn label_and_css() {
        assert_eq!(FontSpec::default().label(), "System default");
        assert_eq!(
            FontSpec::new("Source Sans 3", Some(11.0)).label(),
            "Source Sans 3 11"
        );
        assert_eq!(FontSpec::new("Serif", None).label(), "Serif");
        assert_eq!(FontSpec::default().css_declarations(true), "");
        assert_eq!(
            FontSpec::new("", Some(13.0)).css_declarations(true),
            "font-size: 13pt;"
        );
        let spec = FontSpec::new("A\"B", Some(12.0));
        let css = spec.css_declarations(false);
        let fallback = if cfg!(windows) { ", \"Segoe UI\"" } else { "" };
        assert_eq!(
            css,
            format!("font-family: \"A\\\"B\"{fallback}; font-size: 12pt;")
        );
    }

    #[test]
    fn a_chosen_family_keeps_fallbacks_where_the_system_needs_them() {
        let none: [&str; 0] = [];
        assert_eq!(fallback_families(true, false), none);
        assert_eq!(fallback_families(false, false), none);
        assert_eq!(fallback_families(true, true), ["monospace", "Segoe UI"]);
        assert_eq!(fallback_families(false, true), ["Segoe UI"]);
        let list = FontSpec::new("Monospace", None).family_list(true);
        let expected = if cfg!(windows) {
            "Monospace,Segoe UI"
        } else {
            "Monospace"
        };
        assert_eq!(list, expected);
    }
}
