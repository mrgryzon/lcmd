//! The only way into gdk-pixbuf, and into GTK's own picture loaders, for bytes
//! of a file, an archive, the clipboard or a cache.
//!
//! Two rules hold here. The type of a picture is always named: gdk-pixbuf's
//! loaders for ICNS and QTIF guess the type of the picture inside, so that a
//! file that only looks like one of them could bring any picture to any loader.
//! And a JPEG goes without its colour profiles to a loader that only stores
//! them: the JPEG loader of gdk-pixbuf writes out of bounds for a crafted
//! profile in several segments (CVE-2026-81893). Where gdk-pixbuf leaves JPEG to
//! glycin, the profile is applied and the faulty code is not there: the file
//! goes on unchanged.

use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use gtk::gdk;
use gtk::gdk_pixbuf::{Pixbuf, PixbufError, PixbufLoader};
use gtk::prelude::*;
use lcmd_core::image::jpeg::{self, Broken, ProfileFilter};
use lcmd_core::image::{MAX_FILE_BYTES, PictureFormat};

use super::mime_types;
use crate::i18n::gettext;

/// A photo of four coloured quarters with a small, sound profile in one segment
/// that swaps red and green.
const SWAPPED: &[u8] = include_bytes!("swapped-profile.jpg");

/// Whether JPEG files have to go without their profiles. Asked of the loader
/// itself, once: the version does not tell how gdk-pixbuf was built.
static WITHOUT_PROFILES: LazyLock<bool> = LazyLock::new(|| {
    let shown = Loader::with_type("image/jpeg", false)
        .and_then(|loader| loader.decode(SWAPPED))
        .ok();
    !applies_profiles(shown.as_ref())
});

/// What the loader made of [`SWAPPED`]: only colours that the profile changed
/// tell that it is applied. An error, or anything else, does not.
fn applies_profiles(shown: Option<&Pixbuf>) -> bool {
    let Some(pixbuf) = shown.filter(|pixbuf| pixbuf.option("icc-profile").is_none()) else {
        return false;
    };
    // The middle of the first quarter, which is red without the profile.
    let row = pixbuf.height() / 4 * pixbuf.rowstride();
    let at = usize::try_from(row + pixbuf.width() / 4 * pixbuf.n_channels()).unwrap_or(usize::MAX);
    let bytes = pixbuf.read_pixel_bytes();
    matches!(bytes.get(at..), Some([red, green, ..]) if *green > 180 && *red < 80)
}

fn damaged() -> glib::Error {
    glib::Error::new(
        PixbufError::CorruptImage,
        &gettext("the image data is damaged"),
    )
}

struct Damaged(glib::Error);

impl From<Broken> for Damaged {
    fn from(_: Broken) -> Self {
        Self(damaged())
    }
}

/// A loader of gdk-pixbuf for one picture of a known type.
pub struct Loader {
    loader: PixbufLoader,
    profiles: Option<ProfileFilter>,
}

impl Loader {
    pub fn new(format: PictureFormat) -> Result<Self, glib::Error> {
        let filter = format == PictureFormat::Jpeg && *WITHOUT_PROFILES;
        let mut opened = Err(unknown_type());
        for mime in mime_types(format) {
            opened = Self::with_type(mime, filter);
            if opened.is_ok() {
                break;
            }
        }
        opened
    }

    /// A loader for a file that is none of the [`PictureFormat`]s, by its first
    /// bytes: one of the simple formats that need no loader for what is inside.
    pub fn for_other(start: &[u8]) -> Result<Self, glib::Error> {
        Self::with_type(other_type(start).ok_or_else(unknown_type)?, false)
    }

    fn with_type(mime: &str, filter: bool) -> Result<Self, glib::Error> {
        Ok(Self {
            loader: PixbufLoader::with_mime_type(mime)?,
            profiles: filter.then(ProfileFilter::default),
        })
    }

    /// Scales the picture while it is decoded to what `size` makes of its own
    /// width and height.
    pub fn scale(&self, size: impl Fn(i32, i32) -> (i32, i32) + 'static) {
        self.loader
            .connect_size_prepared(move |loader, width, height| {
                let (width, height) = size(width.max(1), height.max(1));
                loader.set_size(width, height);
            });
    }

    /// Hands on the next piece of the file.
    pub fn write(&mut self, piece: &[u8]) -> Result<(), glib::Error> {
        let loader = &self.loader;
        match &mut self.profiles {
            Some(filter) => filter
                .pass(piece, |piece| loader.write(piece).map_err(Damaged))
                .map_err(|error| error.0),
            None => loader.write(piece),
        }
    }

    /// The picture, after the last piece.
    pub fn finish(mut self) -> Result<Pixbuf, glib::Error> {
        if let Some(filter) = self.profiles.take() {
            filter
                .finish(|piece| self.loader.write(piece).map_err(Damaged))
                .map_err(|error| error.0)?;
        }
        self.loader.close()?;
        self.loader.pixbuf().ok_or_else(damaged)
    }

    /// A whole file.
    pub fn decode(mut self, bytes: &[u8]) -> Result<Pixbuf, glib::Error> {
        self.write(bytes)?;
        self.finish()
    }
}

impl Drop for Loader {
    /// A loader must not be dropped open; closing it twice does nothing.
    fn drop(&mut self) {
        let _ = self.loader.close();
    }
}

fn unknown_type() -> glib::Error {
    glib::Error::new(
        PixbufError::UnknownType,
        &gettext("the image data is damaged"),
    )
}

/// The type of the simple formats that gdk-pixbuf may read and lcmd has no name
/// for, by the signatures of gdk-pixbuf. Never a JPEG, and none that opens
/// another loader without naming the type (the one for ANI names ICO).
fn other_type(start: &[u8]) -> Option<&'static str> {
    Some(match start {
        // ICNS and QTIF.
        [b'i', b'c', b'n', b's', ..] | [_, _, _, _, b'i', b'd', b'a' | b's', b't' | b'c', ..] => {
            return None;
        }
        // Icons that `recognise` is too careful for, and cursors.
        [0, 0, 1 | 2, 0, count, 0, ..] if *count > 0 => "image/x-icon",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'A',
            b'C',
            b'O',
            b'N',
            ..,
        ] => "application/x-navi-animation",
        [b'P', b'1'..=b'6', ..] => "image/x-portable-anymap",
        _ if start.starts_with(b"/* XPM */") => "image/x-xpixmap",
        _ if start.starts_with(b"#define ") || start.starts_with(b"/*") => "image/x-xbitmap",
        [_, 1, 1 | 9, ..] | [_, 0, 2 | 3 | 10 | 11, ..] => "image/x-tga",
        _ => return None,
    })
}

/// A PNG file that lcmd or another program put into a cache of thumbnails. It is
/// never read as anything else.
pub fn cached_thumbnail(path: &Path) -> Result<Pixbuf, glib::Error> {
    let failed =
        |error: std::io::Error| glib::Error::new(gio::IOErrorEnum::Failed, &error.to_string());
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES).read_to_end(&mut bytes))
        .map_err(failed)?;
    // glycin would tell the type by the content, whatever it is asked for.
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(damaged());
    }
    Loader::new(PictureFormat::Png)?.decode(&bytes)
}

/// Decodes a whole file with the loader of GTK where it has one, else with that
/// of gdk-pixbuf.
pub fn texture(bytes: Vec<u8>, format: Option<PictureFormat>) -> Result<gdk::Texture, glib::Error> {
    // GTK reads these itself. What it does not know of PNG and JPEG goes on to
    // gdk-pixbuf, which tells both by their first bytes.
    let bytes = match format {
        Some(PictureFormat::Jpeg) if *WITHOUT_PROFILES => {
            jpeg::without_profiles(&bytes).map_err(|_| damaged())?
        }
        Some(PictureFormat::Png | PictureFormat::Jpeg | PictureFormat::Tiff) => bytes,
        _ => {
            let loader = format.map_or_else(|| Loader::for_other(&bytes), Loader::new)?;
            return Ok(gdk::Texture::for_pixbuf(&loader.decode(&bytes)?));
        }
    };
    gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
}

#[cfg(test)]
#[path = "door_tests.rs"]
mod tests;
