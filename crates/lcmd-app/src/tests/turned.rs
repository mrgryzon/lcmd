//! The fixtures of photos that the Exif orientation turns
//! (`lcmd-formats/tests/fixtures/image/`), for the tests of the viewer and of
//! thumbnails. Upright, each is 48 by 32 pixels with four coloured quarters.

use gtk::prelude::*;

macro_rules! turned {
    ($($name:literal),*) => {
        &[$((
            $name,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../lcmd-formats/tests/fixtures/image/",
                $name
            )),
        )),*]
    };
}

/// Every fixture; AVIF only where lcmd decodes it itself.
pub(crate) fn fixtures() -> Vec<(&'static str, &'static [u8])> {
    let all: &[(&str, &[u8])] = turned!(
        "turned-1.jpg",
        "turned-2.jpg",
        "turned-3.jpg",
        "turned-4.jpg",
        "turned-5.jpg",
        "turned-6.jpg",
        "turned-7.jpg",
        "turned-8.jpg",
        "turned-6.tif",
        "turned-6.webp",
        "turned-6.avif",
        "turned-6-irot.avif"
    );
    all.iter()
        .filter(|(name, _)| {
            lcmd_core::image::PictureFormat::Avif.is_decoded_here() || !name.ends_with("avif")
        })
        .copied()
        .collect()
}

/// The quarters of the texture, top left, top right, bottom left and bottom
/// right, each named by the nearest of red, green, blue and white: `"RGBW"`
/// for an upright photo.
pub(crate) fn quarters(texture: &gtk::gdk::Texture) -> String {
    let mut downloader = gtk::gdk::TextureDownloader::new(texture);
    downloader.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
    let (bytes, stride) = downloader.download_bytes();
    let (width, height) = (
        usize::try_from(texture.width()).unwrap(),
        usize::try_from(texture.height()).unwrap(),
    );
    let colours = [
        ('R', [230_i32, 30, 30]),
        ('G', [30, 200, 30]),
        ('B', [30, 30, 230]),
        ('W', [230, 230, 230]),
    ];
    [(1, 1), (3, 1), (1, 3), (3, 3)]
        .into_iter()
        .map(|(x, y)| {
            let at = height * y / 4 * stride + width * x / 4 * 4;
            let distance = |colour: &[i32; 3]| {
                (0..3)
                    .map(|channel| (i32::from(bytes[at + channel]) - colour[channel]).pow(2))
                    .sum::<i32>()
            };
            colours
                .iter()
                .min_by_key(|(_, colour)| distance(colour))
                .map_or('?', |(name, _)| *name)
        })
        .collect()
}

/// [`quarters`] of the picture that a widget shows.
pub(crate) fn shown_quarters(picture: &gtk::Picture) -> String {
    let texture = picture
        .paintable()
        .and_downcast::<gtk::gdk::Texture>()
        .expect("a texture");
    quarters(&texture)
}
