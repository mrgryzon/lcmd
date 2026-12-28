//! Viewer providers: the table of the manifest (`kind = "viewer"`), and the
//! parameters, partial results and limits of `viewer.picture` and
//! `viewer.show`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::archive::{self, RawSignature, Signature};
use crate::manifest::{ManifestError, ensure, is_valid_name, name_in};
use crate::message::Source;

/// The `kind` of a viewer provider in `provides`.
pub const KIND: &str = "viewer";

/// Decodes a picture ([`PictureParams`], [`PictureInfo`] as a partial result).
pub const PICTURE: &str = "viewer.picture";
/// Shows other content ([`ShowParams`], [`ShowPart`] as partial results,
/// [`ShowReply`]).
pub const SHOW: &str = "viewer.show";

/// The longest side of a picture, in pixels.
pub const MAX_SIDE: u64 = 32_768;
/// The most pixels of a picture, as for those lcmd decodes itself.
pub const MAX_PIXELS: u64 = 100_000_000;
/// The most bytes of `rgba` data, the padding of the rows included.
pub const MAX_RGBA_BYTES: u64 = 512 * 1024 * 1024;
/// The most bytes of `png` data.
pub const MAX_PNG_BYTES: u64 = 64 * 1024 * 1024;
/// The most bytes of text; the rest is not shown.
pub const MAX_TEXT_BYTES: u64 = 64 * 1024 * 1024;
/// The most bytes of Markdown; the rest is not shown.
pub const MAX_MARKDOWN_BYTES: u64 = 4 * 1024 * 1024;
/// The most highlighting spans; the rest is not coloured.
pub const MAX_SPANS: usize = 200_000;
/// The most columns of a table.
pub const MAX_COLUMNS: usize = 64;
/// The most rows of a table or of `rows`; the rest is not shown.
pub const MAX_ROWS: usize = 10_000;
/// The most cells of a table; the rest is not shown.
pub const MAX_CELLS: usize = 100_000;
/// The longest text of a cell, in characters; the rest is cut.
pub const MAX_CELL: usize = 1024;

const MAX_ID: usize = 32;
const MAX_ITEMS: usize = 64;
const MAX_LABELS: usize = 200;

/// What a provider answers with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Give {
    Picture,
    Text,
    Markdown,
    Rows,
    Table,
}

impl Give {
    pub const ALL: [Self; 5] = [
        Self::Picture,
        Self::Text,
        Self::Markdown,
        Self::Rows,
        Self::Table,
    ];

    /// The word in the manifest and in `as`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Picture => "picture",
            Self::Text => "text",
            Self::Markdown => "markdown",
            Self::Rows => "rows",
            Self::Table => "table",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|give| give.as_str() == word)
    }
}

/// A checked table of `provides` with the kind `viewer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerType {
    /// The stable name.
    pub id: String,
    pub name: String,
    /// The name in other languages, by language tag.
    pub names: BTreeMap<String, String>,
    /// Lower case, with the dot.
    pub suffixes: Vec<String>,
    /// MIME types in lower case.
    pub mime_types: Vec<String>,
    pub signatures: Vec<Signature>,
    /// Either [`Give::Picture`] alone, or what `viewer.show` may answer.
    pub gives: Vec<Give>,
    /// The panels show thumbnails of these files.
    pub thumbnails: bool,
}

#[derive(Deserialize)]
struct RawType {
    id: String,
    name: String,
    #[serde(default)]
    names: BTreeMap<String, String>,
    #[serde(default)]
    suffixes: Vec<String>,
    #[serde(default)]
    mime_types: Vec<String>,
    #[serde(default)]
    signatures: Vec<RawSignature>,
    #[serde(default)]
    gives: Vec<String>,
    #[serde(default)]
    thumbnails: bool,
}

impl ViewerType {
    /// Checks the keys of a table of `provides`.
    pub fn from_details(details: &toml::Table) -> Result<Self, ManifestError> {
        let raw: RawType = details
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| ManifestError::Syntax(error.message().to_owned()))?;
        ensure(
            crate::metadata::is_key_part(&raw.id, MAX_ID),
            "id",
            "only a-z, 0-9, \"-\" and \"_\", at most 32",
        )?;
        ensure(
            is_valid_name(&raw.name)
                && raw.names.len() <= MAX_LABELS
                && raw.names.values().all(|name| is_valid_name(name)),
            "name",
            "empty, too long, too many or with control characters",
        )?;
        ensure(
            raw.suffixes.len() <= MAX_ITEMS
                && raw.suffixes.iter().all(|suffix| archive::is_suffix(suffix)),
            "suffixes",
            "too many, or one is not a dot and lower case characters",
        )?;
        ensure(
            raw.mime_types.len() <= MAX_ITEMS
                && raw.mime_types.iter().all(|mime| archive::is_mime(mime)),
            "mime_types",
            "too many, or one is not a MIME type in lower case",
        )?;
        ensure(raw.signatures.len() <= MAX_ITEMS, "signatures", "too many")?;
        let signatures = raw
            .signatures
            .iter()
            .map(RawSignature::check)
            .collect::<Option<Vec<_>>>()
            .ok_or(ManifestError::Invalid {
                key: "signatures",
                reason: "not 2 to 64 bytes in hexadecimal digits near the start or end",
            })?;
        ensure(
            !(raw.suffixes.is_empty() && raw.mime_types.is_empty() && signatures.is_empty()),
            "provides",
            "a viewer needs suffixes, mime_types or signatures",
        )?;
        // Words of later versions are ignored.
        let mut gives: Vec<Give> = Vec::new();
        for word in raw.gives.iter().take(MAX_ITEMS) {
            if let Some(give) = Give::parse(word)
                && !gives.contains(&give)
            {
                gives.push(give);
            }
        }
        ensure(
            !gives.is_empty() && (gives.len() == 1 || !gives.contains(&Give::Picture)),
            "gives",
            "\"picture\" alone, or some of \"text\", \"markdown\", \"rows\" and \"table\"",
        )?;
        ensure(
            !raw.thumbnails || gives == [Give::Picture],
            "thumbnails",
            "only for pictures",
        )?;
        Ok(Self {
            id: raw.id,
            name: raw.name,
            names: raw.names,
            suffixes: raw.suffixes,
            mime_types: raw.mime_types,
            signatures,
            gives,
            thumbnails: raw.thumbnails,
        })
    }

    /// The name in `language`, or the general one.
    pub fn name_in(&self, language: &str) -> &str {
        name_in(&self.names, language).unwrap_or(&self.name)
    }

    pub fn is_picture(&self) -> bool {
        self.gives == [Give::Picture]
    }
}

/// Parameters of [`PICTURE`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureParams {
    /// The id of the table of the manifest.
    pub id: String,
    pub source: Source,
    /// The longest edge that is needed, in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_edge: Option<u32>,
}

/// The bytes of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    Png,
    /// 8 bits per channel, the alpha not multiplied into the colours.
    Rgba,
}

fn yes() -> bool {
    true
}

/// The partial result of [`PICTURE`], before the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureInfo {
    pub width: u64,
    pub height: u64,
    /// The orientation stored in the file is applied to the pixels already.
    #[serde(default = "yes")]
    pub oriented: bool,
    /// The Exif orientation still to be applied, 1 to 8; without it lcmd reads
    /// the one of the file. Only with `oriented = false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<u8>,
    #[serde(default)]
    pub alpha: bool,
    pub format: PixelFormat,
    /// Bytes from one row to the next, for `rgba`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stride: Option<u64>,
}

/// What a [`PictureInfo`] asks lcmd to hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureLayout {
    pub width: u32,
    pub height: u32,
    /// For `rgba`, the bytes of a row; 0 for `png`.
    pub stride: usize,
    /// For `rgba`, the exact number of bytes of the data; for `png`, the most.
    pub bytes: u64,
}

/// Why the numbers of a picture are refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureRefusal {
    /// Larger than lcmd takes.
    TooLarge,
    /// Zero, or a stride that does not fit the width.
    Wrong,
}

impl PictureInfo {
    /// Checks the numbers, without overflow.
    pub fn layout(&self) -> Result<PictureLayout, PictureRefusal> {
        let (width, height) = (self.width, self.height);
        if width == 0 || height == 0 {
            return Err(PictureRefusal::Wrong);
        }
        if width > MAX_SIDE
            || height > MAX_SIDE
            || width
                .checked_mul(height)
                .is_none_or(|pixels| pixels > MAX_PIXELS)
        {
            return Err(PictureRefusal::TooLarge);
        }
        let (stride, bytes) = match self.format {
            PixelFormat::Png => (0, MAX_PNG_BYTES),
            PixelFormat::Rgba => {
                let stride = self.stride.unwrap_or(width * 4);
                if stride < width * 4 {
                    return Err(PictureRefusal::Wrong);
                }
                let bytes = stride
                    .checked_mul(height)
                    .filter(|bytes| *bytes <= MAX_RGBA_BYTES)
                    .ok_or(PictureRefusal::TooLarge)?;
                (stride, bytes)
            }
        };
        let too_large = |_| PictureRefusal::TooLarge;
        Ok(PictureLayout {
            width: u32::try_from(width).map_err(too_large)?,
            height: u32::try_from(height).map_err(too_large)?,
            stride: usize::try_from(stride).map_err(|_| PictureRefusal::TooLarge)?,
            bytes,
        })
    }
}

/// Parameters of [`SHOW`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowParams {
    /// The id of the table of the manifest.
    pub id: String,
    pub source: Source,
}

/// A span to colour: the line (from 0), the first byte and the byte after the
/// last in the line's UTF-8 text, and the kind.
pub type TextSpan = (u64, u32, u32, String);

/// A partial result of [`SHOW`]. The first has `as` (and `columns` for a
/// table); later ones add `rows` or `spans`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowPart {
    /// `text`, `markdown`, `rows` or `table`.
    #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
    pub show_as: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spans: Option<Vec<TextSpan>>,
}

/// The result of [`SHOW`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowReply {
    /// The plugin left something of the file out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
        id = "qoi"
        name = "QOI picture"
        suffixes = [".qoi"]
        mime_types = ["image/qoi"]
        signatures = [{ bytes = "71 6f 69 66" }]
        gives = ["picture", "later"]
        thumbnails = true
    "#;

    fn parse(text: &str) -> Result<ViewerType, ManifestError> {
        ViewerType::from_details(&toml::from_str(text).unwrap())
    }

    #[test]
    fn a_table_is_read() {
        let found = parse(GOOD).unwrap();
        assert!(found.is_picture() && found.thumbnails);
        assert_eq!(found.signatures[0].bytes, b"qoif");
    }

    #[test]
    fn bad_tables_are_refused() {
        for (from, to) in [
            ("\"qoi\"", "\"a.b\""),
            ("\"QOI picture\"", "\"\""),
            ("\".qoi\"", "\"qoi\""),
            ("\"image/qoi\"", "\"Image\""),
            ("71 6f 69 66", "7"),
            ("\"picture\", \"later\"", "\"picture\", \"text\""),
            ("\"picture\", \"later\"", "\"later\""),
            ("\"picture\", \"later\"", "\"table\""),
        ] {
            assert!(GOOD.contains(from), "{from}");
            assert!(parse(&GOOD.replacen(from, to, 1)).is_err(), "{to}");
        }
        assert!(parse("id = \"a\"\nname = \"A\"\ngives = [\"text\"]").is_err());
    }

    #[test]
    fn the_numbers_of_a_picture_are_checked_without_overflow() {
        let info = |width, height, stride| PictureInfo {
            width,
            height,
            oriented: true,
            orientation: None,
            alpha: true,
            format: PixelFormat::Rgba,
            stride,
        };
        let layout = info(3, 2, None).layout().unwrap();
        assert_eq!((layout.stride, layout.bytes), (12, 24));
        assert_eq!(info(3, 2, Some(16)).layout().unwrap().bytes, 32);
        for (width, height, stride, refusal) in [
            (0, 1, None, PictureRefusal::Wrong),
            (1, 0, None, PictureRefusal::Wrong),
            (3, 2, Some(11), PictureRefusal::Wrong),
            (MAX_SIDE + 1, 1, None, PictureRefusal::TooLarge),
            (u64::MAX, u64::MAX, None, PictureRefusal::TooLarge),
            (20_000, 20_000, None, PictureRefusal::TooLarge),
            (3, 2, Some(u64::MAX), PictureRefusal::TooLarge),
            (1, 2, Some(MAX_RGBA_BYTES), PictureRefusal::TooLarge),
        ] {
            assert_eq!(
                info(width, height, stride).layout(),
                Err(refusal),
                "{width} {height} {stride:?}"
            );
        }
    }
}
