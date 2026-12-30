//! Turning the bytes of a picture into something GTK can show, for the viewer,
//! Quick View, thumbnails and the preview of a pasted picture.
//!
//! WebP, AVIF, JPEG XL, BMP and ICO are decoded by `lcmd_core::image`, the other
//! formats by the loaders of GTK and gdk-pixbuf. SVG drawings go to gdk-pixbuf by type
//! and without a file name, so that they have no base address: librsvg then
//! reads no file and no web address that a drawing refers to. HEIC is shown
//! where the system has a loader for it; lcmd has none in any package.
//!
//! Photos are shown upright: the Exif orientation of JPEG, TIFF, WebP and AVIF
//! is applied. The loaders of GTK and gdk-pixbuf turn no JPEG by themselves,
//! and their TIFF readers only mirror some of them, so a JPEG or TIFF that is
//! not upright goes to a gdk-pixbuf loader, which tells what is left to do
//! (`apply_embedded_orientation`). A loader for HEIC turns by itself.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fmt;
use std::rc::Rc;

use gtk::gdk;
use gtk::gdk_pixbuf::{Colorspace, Pixbuf, PixbufError};
use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::image::{self, PictureError, PictureFormat, RgbaPicture};
use lcmd_core::metadata::exif_orientation;
use lcmd_core::plugin_viewer::read::{self, Pixels, PluginPicture};

use crate::i18n::{Fill, gettext};

pub mod door;

use door::Loader;

/// A drawing is rendered with at most this many pixels on a side, and in all:
/// zoomed in further, it is scaled up.
const MAX_DRAWING_SIDE: f64 = 8192.0;
const MAX_DRAWING_PIXELS: f64 = 32_000_000.0;
/// A picture of a document with more pixels is not decoded.
const MAX_SOURCE_PIXELS: i64 = 100_000_000;

/// Why a picture cannot be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    Cancelled,
    /// Nothing here reads the format. With `listed`, the system names a loader
    /// for it that did not work: it is incomplete, or the file is damaged.
    NoDecoder {
        format: PictureFormat,
        listed: bool,
    },
    /// The XML of a drawing could not be drawn.
    Drawing(String),
    Failed(String),
}

impl From<PictureError> for LoadError {
    fn from(error: PictureError) -> Self {
        match error {
            PictureError::Cancelled => Self::Cancelled,
            error => Self::Failed(error.to_string()),
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str(&gettext("image load cancelled")),
            Self::NoDecoder { format, listed } => {
                f.write_str(&no_decoder(*format, *listed, can_install()))
            }
            Self::Drawing(text) | Self::Failed(text) => f.write_str(text),
        }
    }
}

/// Whether a decoder that the user installs is used: on Linux, unless the
/// loaders come with the package.
fn can_install() -> bool {
    cfg!(target_os = "linux")
        && std::env::var_os("APPIMAGE").is_none()
        && !std::path::Path::new("/.flatpak-info").exists()
}

fn no_decoder(format: PictureFormat, listed: bool, can_install: bool) -> String {
    let text = match (listed, can_install) {
        // Translators: shown in place of an image; {format} is the name of an image format, such as HEIC.
        (false, true) => gettext(
            "The system has no decoder for {format} images. Once one is installed, lcmd shows them. The metadata and the bytes of the file can be viewed without it.",
        ),
        // Translators: shown in place of an image; {format} is the name of an image format, such as HEIC.
        (false, false) => gettext(
            "There is no decoder for {format} images here. The metadata and the bytes of the file can still be viewed.",
        ),
        // Translators: shown in place of an image; {format} is the name of an image format, such as HEIC.
        (true, true) => gettext(
            "The system could not decode this {format} image. The file may be damaged, or a decoder may have to be installed. The metadata and the bytes of the file can still be viewed.",
        ),
        // Translators: shown in place of an image; {format} is the name of an image format, such as HEIC.
        (true, false) => gettext(
            "The system could not decode this {format} image. The metadata and the bytes of the file can still be viewed.",
        ),
    };
    text.fill(&[("format", &format.name())])
}

/// A picture ready to be shown.
pub struct Picture {
    pub texture: gdk::Texture,
    /// The size in pixels at 100%.
    pub size: (i32, i32),
    /// The source of a drawing, which is rendered again for another scale.
    pub drawing: Option<Drawing>,
}

/// An SVG drawing (its XML, not compressed).
#[derive(Clone)]
pub struct Drawing {
    xml: glib::Bytes,
}

impl Drawing {
    /// Renders the drawing at this size.
    pub fn render(&self, size: (i32, i32)) -> Result<gdk::Texture, LoadError> {
        let (pixbuf, _) = draw(&self.xml, move |_, _| size)?;
        Ok(gdk::Texture::for_pixbuf(&pixbuf))
    }
}

/// The size a drawing is rendered at to fill `width` by `height` pixels: the
/// same, or less in proportion where that would take too much memory.
#[allow(clippy::cast_possible_truncation)] // Clamped to MAX_DRAWING_SIDE.
pub fn drawing_size(width: f64, height: f64) -> (i32, i32) {
    let (width, height) = (width.max(1.0), height.max(1.0));
    let scale = (MAX_DRAWING_SIDE / width.max(height))
        .min((MAX_DRAWING_PIXELS / (width * height)).sqrt())
        .min(1.0);
    let side = |length: f64| (length * scale).round().clamp(1.0, MAX_DRAWING_SIDE) as i32;
    (side(width), side(height))
}

/// The pixels of a picture that a viewer plugin sent, turned upright and at most
/// `max_edge` pixels on a side.
pub fn from_plugin(
    picture: PluginPicture,
    max_edge: Option<u32>,
) -> Result<RgbaPicture, LoadError> {
    let damaged = || LoadError::Failed(gettext("the image data is damaged"));
    let pixels = match picture.pixels {
        Pixels::Rgba(pixels) => pixels,
        Pixels::Png(bytes) => {
            let error = |error: glib::Error| LoadError::Failed(error.message().to_owned());
            let pixbuf = Loader::new(PictureFormat::Png)
                .and_then(|loader| loader.decode(&bytes))
                .map_err(error)?;
            rgba_of(&pixbuf).ok_or_else(damaged)?
        }
    };
    read::adjust(pixels, picture.orientation, max_edge).ok_or_else(damaged)
}

/// The pixels of a pixbuf as RGBA without padding.
fn rgba_of(pixbuf: &Pixbuf) -> Option<RgbaPicture> {
    let pixbuf = if pixbuf.has_alpha() {
        pixbuf.clone()
    } else {
        pixbuf.add_alpha(false, 0, 0, 0).ok()?
    };
    let width = u32::try_from(pixbuf.width()).ok()?;
    let height = u32::try_from(pixbuf.height()).ok()?;
    let stride = usize::try_from(pixbuf.rowstride()).ok()?;
    let row = width as usize * 4;
    let bytes = pixbuf.read_pixel_bytes();
    let pixels: Vec<u8> = bytes
        .chunks(stride)
        .take(height as usize)
        .filter_map(|line| line.get(..row))
        .flatten()
        .copied()
        .collect();
    RgbaPicture::from_pixels(width, height, pixels).ok()
}

/// A picture of decoded pixels, ready to be shown.
pub fn shown(picture: RgbaPicture) -> Picture {
    let texture = texture_of(picture);
    Picture {
        size: (texture.width(), texture.height()),
        texture,
        drawing: None,
    }
}

/// A pixbuf of decoded pixels.
pub fn pixbuf_of(picture: RgbaPicture) -> Pixbuf {
    let stride = i32::try_from(picture.stride()).unwrap_or(i32::MAX);
    let (width, height) = (side(picture.width), side(picture.height));
    Pixbuf::from_bytes(
        &glib::Bytes::from_owned(picture.pixels),
        Colorspace::Rgb,
        true,
        8,
        width,
        height,
        stride,
    )
}

/// Decodes a picture; `name` is a hint for its format.
pub fn load(bytes: Vec<u8>, name: &OsStr, cancel: &CancelToken) -> Result<Picture, LoadError> {
    let format = image::recognise(&bytes, name);
    if format == Some(PictureFormat::Svg) {
        let xml = match image::svg::unpack(&bytes, cancel)? {
            std::borrow::Cow::Borrowed(_) => bytes,
            std::borrow::Cow::Owned(xml) => xml,
        };
        let xml = glib::Bytes::from_owned(xml);
        let (pixbuf, size) = draw(&xml, |width, height| {
            drawing_size(f64::from(width), f64::from(height))
        })?;
        return Ok(Picture {
            texture: gdk::Texture::for_pixbuf(&pixbuf),
            size,
            drawing: Some(Drawing { xml }),
        });
    }
    let orientation = format.map_or(1, |format| orientation(&bytes, format));
    if orientation != 1
        && let Some(format @ (PictureFormat::Jpeg | PictureFormat::Tiff)) = format
        && let Some(texture) = upright_by_loader(&bytes, format)
    {
        return Ok(Picture {
            size: (texture.width(), texture.height()),
            texture,
            drawing: None,
        });
    }
    let own = format.filter(|format| format.is_decoded_here());
    let texture = match own
        .map(|format| image::decode_with_exif(&bytes, format, None, cancel, orientation))
    {
        Some(Ok(picture)) => texture_of(picture),
        // A variant of the format that a loader of the system may know.
        Some(Err(error @ PictureError::Unsupported(_))) => {
            door::texture(bytes, format).map_err(|_| error)?
        }
        Some(Err(error)) => return Err(error.into()),
        None => door::texture(bytes, format).map_err(|error| system_error(&error, format))?,
    };
    Ok(Picture {
        size: (texture.width(), texture.height()),
        texture,
        drawing: None,
    })
}

/// Decodes a picture to show it at most `edge` pixels wide and high, for the
/// pictures of a rendered document.
pub fn load_bounded(
    bytes: Vec<u8>,
    name: &OsStr,
    edge: i32,
    cancel: &CancelToken,
) -> Result<gdk::Texture, LoadError> {
    let Some(format) = image::recognise(&bytes, name) else {
        return Err(LoadError::Failed(gettext("the image data is damaged")));
    };
    if format == PictureFormat::Svg {
        return load(bytes, name, cancel).map(|picture| picture.texture);
    }
    if format.is_decoded_here() {
        return small(&bytes, format, edge, cancel).map(|pixbuf| gdk::Texture::for_pixbuf(&pixbuf));
    }
    let error = |error: glib::Error| LoadError::Failed(error.message().to_owned());
    let loader = Loader::new(format).map_err(error)?;
    let too_large = Rc::new(Cell::new(false));
    loader.scale({
        let too_large = too_large.clone();
        move |width, height| {
            if i64::from(width) * i64::from(height) > MAX_SOURCE_PIXELS {
                too_large.set(true);
                (1, 1)
            } else if width.max(height) > edge {
                let scale = f64::from(edge) / f64::from(width.max(height));
                #[allow(clippy::cast_possible_truncation)] // At most `edge`.
                let side = |length: i32| (f64::from(length) * scale).round().max(1.0) as i32;
                (side(width), side(height))
            } else {
                (width, height)
            }
        }
    });
    let pixbuf = loader.decode(&bytes).map_err(error)?;
    if too_large.get() {
        return Err(LoadError::Failed(gettext("the image data is damaged")));
    }
    Ok(gdk::Texture::for_pixbuf(&upright(pixbuf, format)))
}

/// The Exif orientation of a picture that lcmd turns itself; 1 (upright) for
/// every other format.
fn orientation(bytes: &[u8], format: PictureFormat) -> u8 {
    match format {
        PictureFormat::Jpeg | PictureFormat::Tiff | PictureFormat::WebP | PictureFormat::Avif => {
            exif_orientation(bytes)
        }
        _ => 1,
    }
}

/// A JPEG or TIFF that is not upright, turned; `None` where no loader of
/// gdk-pixbuf reads it.
fn upright_by_loader(bytes: &[u8], format: PictureFormat) -> Option<gdk::Texture> {
    let pixbuf = Loader::new(format).ok()?.decode(bytes).ok()?;
    Some(gdk::Texture::for_pixbuf(&upright(pixbuf, format)))
}

/// What a loader of the system made of a picture of this format, turned as it
/// still has to be. Only JPEG and TIFF: the loaders of other formats turn by
/// themselves (HEIC) or know no orientation.
pub fn upright(pixbuf: Pixbuf, format: PictureFormat) -> Pixbuf {
    match format {
        PictureFormat::Jpeg | PictureFormat::Tiff => {
            pixbuf.apply_embedded_orientation().unwrap_or(pixbuf)
        }
        _ => pixbuf,
    }
}

fn texture_of(picture: RgbaPicture) -> gdk::Texture {
    let stride = picture.stride();
    gdk::MemoryTexture::new(
        side(picture.width),
        side(picture.height),
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(picture.pixels),
        stride,
    )
    .upcast()
}

/// The decoders never return a side that does not fit.
fn side(length: u32) -> i32 {
    i32::try_from(length).unwrap_or(i32::MAX)
}

/// A picture that is decoded or drawn here instead of being streamed into a
/// loader of the system, for a thumbnail of at most `edge` pixels. For a variant
/// of a format that lcmd does not decode, the error is
/// [`LoadError::NoDecoder`]: a loader of the system may know it.
pub fn small(
    bytes: &[u8],
    format: PictureFormat,
    edge: i32,
    cancel: &CancelToken,
) -> Result<Pixbuf, LoadError> {
    if format == PictureFormat::Svg {
        let xml = image::svg::unpack(bytes, cancel)?;
        // Drawings are sharp at any size: small ones fill the thumbnail.
        return draw(&xml, move |width, height| {
            let scale = f64::from(edge) / f64::from(width.max(height).max(1));
            drawing_size(f64::from(width) * scale, f64::from(height) * scale)
        })
        .map(|(pixbuf, _)| pixbuf);
    }
    let edge = u32::try_from(edge.max(1)).unwrap_or(1);
    let orientation = orientation(bytes, format);
    let picture = match image::decode_with_exif(bytes, format, Some(edge), cancel, orientation) {
        Err(PictureError::Unsupported(_)) => {
            return Err(LoadError::NoDecoder {
                format,
                listed: false,
            });
        }
        decoded => decoded?,
    };
    Ok(pixbuf_of(picture))
}

/// Draws SVG at the size that `size` makes of the drawing's own, which is
/// returned too.
fn draw(
    xml: &[u8],
    size: impl Fn(i32, i32) -> (i32, i32) + 'static,
) -> Result<(Pixbuf, (i32, i32)), LoadError> {
    let error = |error: &glib::Error| match error.kind::<PixbufError>() {
        Some(PixbufError::UnknownType) => LoadError::NoDecoder {
            format: PictureFormat::Svg,
            listed: false,
        },
        _ => LoadError::Drawing(error.message().to_owned()),
    };
    let loader = Loader::new(PictureFormat::Svg).map_err(|e| error(&e))?;
    let own = Rc::new(Cell::new((1, 1)));
    loader.scale({
        let own = own.clone();
        move |width, height| {
            own.set((width, height));
            size(width, height)
        }
    });
    let pixbuf = loader.decode(xml).map_err(|e| error(&e))?;
    Ok((pixbuf, own.get()))
}

fn mime_types(format: PictureFormat) -> &'static [&'static str] {
    match format {
        PictureFormat::Png => &["image/png"],
        PictureFormat::Jpeg => &["image/jpeg"],
        PictureFormat::Gif => &["image/gif"],
        PictureFormat::Bmp => &["image/bmp"],
        PictureFormat::Tiff => &["image/tiff"],
        PictureFormat::Ico => &["image/x-icon", "image/vnd.microsoft.icon"],
        PictureFormat::WebP => &["image/webp"],
        PictureFormat::Avif => &["image/avif"],
        PictureFormat::Heif => &["image/heic", "image/heif"],
        PictureFormat::JpegXl => &["image/jxl"],
        PictureFormat::Svg => &["image/svg+xml"],
    }
}

/// Whether something here reads the format, as far as can be told before
/// trying.
pub fn has_decoder(format: PictureFormat) -> bool {
    // GTK itself reads the first three.
    matches!(
        format,
        PictureFormat::Png | PictureFormat::Jpeg | PictureFormat::Tiff
    ) || format.is_decoded_here()
        || Pixbuf::formats().iter().any(|loader| {
            loader
                .mime_types()
                .iter()
                .any(|mime| mime_types(format).contains(&mime.as_str()))
        })
}

/// What a failure of the system's loaders means for a file of this format.
fn system_error(error: &glib::Error, format: Option<PictureFormat>) -> LoadError {
    match format {
        Some(format) if !has_decoder(format) => LoadError::NoDecoder {
            format,
            listed: false,
        },
        // The loader for HEIC is often there without the library that decodes
        // the pictures, which only its error text tells (not translated, and
        // different for each loader).
        Some(PictureFormat::Heif) => LoadError::NoDecoder {
            format: PictureFormat::Heif,
            listed: true,
        },
        _ => LoadError::Failed(error.message().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn svg(width: u32, height: u32, content: &str) -> Vec<u8> {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' \
             xmlns:xlink='http://www.w3.org/1999/xlink' width='{width}' height='{height}'>\
             {content}</svg>"
        )
        .into_bytes()
    }

    fn pixel(pixbuf: &Pixbuf, x: i32, y: i32) -> [u8; 4] {
        let bytes = pixbuf.read_pixel_bytes();
        let channels = pixbuf.n_channels();
        let at = usize::try_from(y * pixbuf.rowstride() + x * channels).unwrap();
        let alpha = if channels == 4 { bytes[at + 3] } else { 255 };
        [bytes[at], bytes[at + 1], bytes[at + 2], alpha]
    }

    #[test]
    fn drawings_are_limited_in_size() {
        assert_eq!(drawing_size(10.0, 20.0), (10, 20));
        assert_eq!(drawing_size(0.2, 0.0), (1, 1));
        assert_eq!(drawing_size(100_000.0, 1.0), (8192, 1));
        let (width, height) = drawing_size(50_000.0, 50_000.0);
        assert!(width == height && (5600..=5700).contains(&width), "{width}");
    }

    #[test]
    fn a_drawing_is_sharp_at_another_size() {
        let xml = svg(10, 10, "<rect width='5' height='10' fill='#0000ff'/>");
        let (small, own) = draw(&xml, |width, height| (width, height)).unwrap();
        assert_eq!((own, small.width(), small.height()), ((10, 10), 10, 10));
        let (large, own) = draw(&xml, |_, _| (200, 200)).unwrap();
        assert_eq!((own, large.width(), large.height()), ((10, 10), 200, 200));
        assert_eq!(pixel(&large, 98, 100), [0, 0, 255, 255]);
        assert_eq!(pixel(&large, 101, 100)[3], 0);
        let thumbnail = super::small(&xml, PictureFormat::Svg, 128, &CancelToken::default());
        assert_eq!(thumbnail.unwrap().width(), 128);
    }

    #[test]
    fn a_drawing_reads_no_file_and_no_address() {
        let folder = std::env::temp_dir().join(format!("lcmd-svg-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let red = folder.join("red.png");
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 8, 8).unwrap();
        pixbuf.fill(0xff00_00ff);
        pixbuf.savev(&red, "png", &[]).unwrap();
        let text = folder.join("rect.txt");
        std::fs::write(&text, "<rect width='100' height='100' fill='#ff0000'/>").unwrap();
        let sheet = folder.join("red.css");
        std::fs::write(&sheet, "rect { fill: #ff0000 }").unwrap();

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        std::thread::spawn({
            let requests = requests.clone();
            move || {
                for stream in listener.incoming() {
                    requests.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.map(|mut stream| stream.read(&mut [0; 16]));
                }
            }
        });

        let file = gio::File::for_path(&red).uri();
        let blue = "<rect width='100' height='100' fill='#0000ff'/>";
        let image = |address: &str| {
            format!(
                "{blue}<image width='100' height='100' href='{address}'/>\
                 <image width='100' height='100' xlink:href='{address}'/>"
            )
        };
        let mut drawings: Vec<Vec<u8>> = [
            file.to_string(),
            red.display().to_string(),
            "red.png".to_owned(),
            format!("http://{address}/red.png"),
        ]
        .iter()
        .map(|address| svg(100, 100, &image(address)))
        .collect();
        for sheet in [
            gio::File::for_path(&sheet).uri().to_string(),
            format!("http://{address}/red.css"),
        ] {
            drawings.push(svg(
                100,
                100,
                &format!("<style>@import url('{sheet}');</style>{blue}"),
            ));
        }
        for text in [
            gio::File::for_path(&text).uri().to_string(),
            format!("http://{address}/rect.txt"),
        ] {
            let mut xml =
                format!("<!DOCTYPE svg [<!ENTITY outside SYSTEM '{text}'>]>").into_bytes();
            xml.extend(svg(100, 100, &format!("{blue}&outside;")));
            drawings.push(xml);
        }
        for xml in drawings {
            let shown = String::from_utf8_lossy(&xml).into_owned();
            // Drawn without what it refers to, or not at all.
            if let Ok((pixbuf, _)) = draw(&xml, |width, height| (width, height)) {
                assert_eq!(pixel(&pixbuf, 50, 50), [0, 0, 255, 255], "{shown}");
            }
        }
        // The same picture is drawn where it is part of the drawing.
        let data = glib::base64_encode(&std::fs::read(&red).unwrap());
        let (pixbuf, _) = draw(
            &svg(100, 100, &image(&format!("data:image/png;base64,{data}"))),
            |width, height| (width, height),
        )
        .unwrap();
        assert_eq!(pixel(&pixbuf, 50, 50), [255, 0, 0, 255]);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_missing_decoder_is_named_with_a_way_out() {
        let heic = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic".to_vec();
        let error = load(heic, OsStr::new("a.heic"), &CancelToken::default())
            .err()
            .expect("not a picture");
        assert!(
            matches!(
                error,
                LoadError::NoDecoder {
                    format: PictureFormat::Heif,
                    ..
                }
            ),
            "{error:?}"
        );
        for listed in [false, true] {
            assert!(no_decoder(PictureFormat::Heif, listed, true).contains("installed"));
            let bundled = no_decoder(PictureFormat::Heif, listed, false);
            assert!(!bundled.contains("install"), "{bundled}");
            for text in [bundled, no_decoder(PictureFormat::Heif, listed, true)] {
                assert!(text.contains("HEIC") && text.contains("metadata"), "{text}");
            }
        }
    }

    #[test]
    fn every_orientation_stands_upright() {
        for (name, bytes) in crate::tests::turned::fixtures() {
            let picture = load(bytes.to_vec(), OsStr::new(name), &CancelToken::default())
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(picture.size, (48, 32), "{name}");
            assert_eq!(
                crate::tests::turned::quarters(&picture.texture),
                "RGBW",
                "{name}"
            );
        }
    }

    /// A tag that cannot be read, and data cut off anywhere, turn nothing.
    #[test]
    fn damaged_photos_are_no_trouble() {
        for (name, bytes) in crate::tests::turned::fixtures() {
            for length in (0..bytes.len()).step_by(7) {
                let _ = load(
                    bytes[..length].to_vec(),
                    OsStr::new(name),
                    &CancelToken::default(),
                );
            }
        }
        let mut jpeg = crate::tests::turned::fixtures()[5].1.to_vec();
        // The value of the orientation: no such one.
        let value = jpeg
            .windows(4)
            .position(|bytes| bytes == [1, 0x12, 0, 3])
            .unwrap()
            + 9;
        assert_eq!(jpeg[value], 6);
        jpeg[value] = 99;
        let picture = load(jpeg, OsStr::new("a.jpg"), &CancelToken::default()).unwrap();
        assert_eq!(picture.size, (32, 48));
    }

    #[test]
    fn a_damaged_drawing_is_told_apart() {
        let error = load(
            b"<svg xmlns='http://www.w3.org/2000/svg'><rect".to_vec(),
            OsStr::new("a.svg"),
            &CancelToken::default(),
        )
        .err();
        assert!(matches!(error, Some(LoadError::Drawing(_))), "{error:?}");
    }
}
