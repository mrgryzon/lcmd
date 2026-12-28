//! The few typed values of a photo, a song or a video that file names are
//! built from ([`MediaDetails`], used by Multi-rename). They come from the
//! same readers as Properties and Quick View, from their typed values and not
//! from the displayed rows.
//!
//! The files are untrusted and the values end up in file names, so text values
//! are made safe here: `/` and `\` become `-` (a tag can never put a file
//! into another folder), control characters are already spaces
//! ([`super::clean_text`]) and leading dots (a hidden file) and surrounding
//! white space are removed. What is left is absent when empty. Everything else
//! (reserved names, length, trailing dots on Windows file systems) is checked
//! by the rename's own name rules.

use std::path::Path;
use std::time::Duration;

use super::{
    Budget, Detected, Metadata, MetadataDateTime, MetadataError, MetadataLimits, MetadataValue,
    ReadSeek, audio, avi, detect, extension, guarded, image, matroska, mpegts, ogg,
    open_nonblocking, read_up_to, video,
};
use crate::n_;
use crate::vfs::CancelToken;

/// One of the values of [`MediaDetails`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaField {
    DateTaken,
    CameraMake,
    CameraModel,
    Width,
    Height,
    Artist,
    Album,
    Title,
    Track,
    Disc,
    Year,
    Genre,
    Duration,
}

impl MediaField {
    pub const ALL: [Self; 13] = [
        Self::DateTaken,
        Self::CameraMake,
        Self::CameraModel,
        Self::Width,
        Self::Height,
        Self::Artist,
        Self::Album,
        Self::Title,
        Self::Track,
        Self::Disc,
        Self::Year,
        Self::Genre,
        Self::Duration,
    ];

    /// The name in masks and scripts (`media.date_taken`).
    pub const fn key(self) -> &'static str {
        match self {
            Self::DateTaken => "date_taken",
            Self::CameraMake => "camera_make",
            Self::CameraModel => "camera_model",
            Self::Width => "width",
            Self::Height => "height",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Title => "title",
            Self::Track => "track",
            Self::Disc => "disc",
            Self::Year => "year",
            Self::Genre => "genre",
            Self::Duration => "duration",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.key() == key)
    }

    /// The sentence for a file without the value (translate with `gettext`).
    pub const fn missing_message(self) -> &'static str {
        match self {
            Self::DateTaken => n_!("This file has no date taken"),
            Self::CameraMake => n_!("This file has no camera maker"),
            Self::CameraModel => n_!("This file has no camera model"),
            Self::Width => n_!("This file has no width"),
            Self::Height => n_!("This file has no height"),
            Self::Artist => n_!("This file has no artist"),
            Self::Album => n_!("This file has no album"),
            Self::Title => n_!("This file has no title"),
            Self::Track => n_!("This file has no track number"),
            Self::Disc => n_!("This file has no disc number"),
            Self::Year => n_!("This file has no year"),
            Self::Genre => n_!("This file has no genre"),
            Self::Duration => n_!("This file has no duration"),
        }
    }
}

/// What a photo, a song or a video says about itself. Values the file does not
/// record are absent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaDetails {
    /// As the camera wrote it, without conversion between time zones.
    pub date_taken: Option<MetadataDateTime>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    /// The stored pixels (a rotation in the EXIF data is not applied).
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track: Option<u32>,
    pub disc: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub duration: Option<Duration>,
}

/// `text` as part of a file name, `None` when nothing is left.
fn safe_text(text: &str) -> Option<String> {
    let text = text
        .chars()
        .map(|c| match c {
            '/' | '\\' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>();
    let text = text
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

impl MediaDetails {
    fn from_metadata(metadata: &Metadata) -> Self {
        let value = |key: &str| metadata.field(key).map(|field| &field.value);
        let text = |key: &str| match value(key) {
            Some(MetadataValue::Text(text)) => safe_text(text),
            _ => None,
        };
        let number = |key: &str| match value(key) {
            Some(MetadataValue::NumberOf { number, .. }) => Some(*number),
            _ => None,
        };
        let duration = |key: &str| match value(key) {
            Some(MetadataValue::Duration(duration)) => Some(*duration),
            _ => None,
        };
        let size = match value("image.dimensions").or_else(|| value("video.dimensions")) {
            Some(MetadataValue::Dimensions { width, height }) => Some((*width, *height)),
            _ => None,
        };
        Self {
            date_taken: match value("camera.date_taken") {
                Some(MetadataValue::DateTime(date)) => Some(*date),
                _ => None,
            },
            camera_make: text("camera.make"),
            camera_model: text("camera.model"),
            width: size.map(|(width, _)| width),
            height: size.map(|(_, height)| height),
            artist: text("tags.artist"),
            album: text("tags.album"),
            title: text("tags.title").or_else(|| text("general.title")),
            track: number("tags.track"),
            disc: number("tags.disc"),
            // The date tag is free text that starts with the year.
            year: text("tags.date").and_then(|date| {
                let digits: String = date.chars().take_while(char::is_ascii_digit).collect();
                (digits.len() == 4)
                    .then(|| digits.parse().ok())
                    .flatten()
                    .filter(|year| *year > 0)
            }),
            genre: text("tags.genre"),
            duration: duration("audio.duration").or_else(|| duration("general.duration")),
        }
    }
}

/// Reads the [`MediaDetails`] of the file at `path`: only pictures, sound and
/// video are looked into (other files, folders and special files give empty
/// details). Bounded like [`super::extract_path_cancellable`].
pub fn extract_media(
    path: &Path,
    limits: &MetadataLimits,
    cancel: &CancelToken,
) -> Result<MediaDetails, MetadataError> {
    // Checked before and after opening, so that a FIFO cannot block.
    if !std::fs::metadata(path)?.is_file() {
        return Ok(MediaDetails::default());
    }
    let mut file = open_nonblocking(path)?;
    if !file.metadata()?.is_file() {
        return Ok(MediaDetails::default());
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let mut source = Budget::new(&mut file as &mut dyn ReadSeek, limits.max_read_bytes);
    source.cancel = Some(cancel.clone());
    let result = read(&mut source, &name, limits);
    if let Some(error) = source.error.take() {
        return Err(MetadataError::Io(error));
    }
    Ok(result?
        .map(|metadata| MediaDetails::from_metadata(&metadata))
        .unwrap_or_default())
}

fn read(
    source: &mut Budget<'_>,
    name: &str,
    limits: &MetadataLimits,
) -> Result<Option<Metadata>, MetadataError> {
    use std::io::{Seek as _, SeekFrom};

    source.seek(SeekFrom::Start(0))?;
    let mut header = [0_u8; 512];
    let length = read_up_to(source, &mut header)?;
    let header = &header[..length];
    if header.is_empty() {
        return Ok(None);
    }
    let extension = extension(name);
    let Some(format) = detect(header, &extension) else {
        return Ok(None);
    };
    source.seek(SeekFrom::Start(0))?;
    Ok(match format {
        Detected::Image => guarded(|| image::extract(source, header)),
        Detected::Audio => guarded(|| audio::extract(source, header, &extension)),
        Detected::IsoMedia => guarded(|| video::extract(source, header, &extension, limits)),
        Detected::Matroska => guarded(|| matroska::extract(source, limits)),
        Detected::Avi => guarded(|| avi::extract(source, limits)),
        Detected::MpegTs => guarded(|| mpegts::extract(source, header, &extension)),
        Detected::OggTheora => guarded(|| ogg::extract(source)),
        Detected::Pdf | Detected::Executable | Detected::Certificate | Detected::Unsupported => {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_values_are_made_safe_for_names() {
        for (text, safe) in [
            ("AC/DC", Some("AC-DC")),
            ("../../x", Some("-..-x")),
            (r"a\b", Some("a-b")),
            ("a\nb\0c", Some("a b c")),
            ("  ...And Justice  ", Some("And Justice")),
            (". . .", None),
            ("..", None),
            ("   ", None),
            ("Vol. 1.", Some("Vol. 1.")),
        ] {
            assert_eq!(safe_text(text).as_deref(), safe, "{text:?}");
        }
    }

    #[test]
    fn every_field_has_a_key_that_leads_back() {
        for field in MediaField::ALL {
            assert_eq!(MediaField::from_key(field.key()), Some(field));
        }
        assert_eq!(MediaField::from_key("artists"), None);
    }
}
