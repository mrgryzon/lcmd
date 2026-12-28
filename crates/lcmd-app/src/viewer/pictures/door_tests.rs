//! What reaches the loaders of gdk-pixbuf, and that nothing goes around the door.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use gtk::gdk_pixbuf::Colorspace;
use lcmd_core::CancelToken;

use super::*;

/// [`SWAPPED`] with its profile in two sound segments.
fn in_two_segments() -> Vec<u8> {
    let (start, rest) = SWAPPED.split_at(2);
    assert_eq!(&rest[..2], [0xFF, 0xE2]);
    let end = 2 + usize::from(u16::from_be_bytes([rest[2], rest[3]]));
    let profile = &rest[4 + b"ICC_PROFILE\0\x01\x01".len()..end];
    let (one, two) = profile.split_at(profile.len() / 2);
    let segment = |number: u8, part: &[u8]| {
        let content = [&b"ICC_PROFILE\0"[..], &[number, 2], part].concat();
        let length = u16::try_from(content.len() + 2).unwrap().to_be_bytes();
        [&[0xFF, 0xE2], &length[..], &content].concat()
    };
    [start, &segment(1, one), &segment(2, two), &rest[end..]].concat()
}

fn without_profile() -> Vec<u8> {
    let plain = jpeg::without_profiles(SWAPPED).unwrap();
    assert!(plain.len() < SWAPPED.len() - 400);
    plain
}

fn decode(bytes: &[u8], filter: bool) -> Pixbuf {
    Loader::with_type("image/jpeg", filter)
        .and_then(|loader| loader.decode(bytes))
        .unwrap()
}

fn pixels(pixbuf: &Pixbuf) -> Vec<u8> {
    pixbuf.read_pixel_bytes().to_vec()
}

#[test]
fn only_changed_colours_tell_that_a_profile_is_applied() {
    let filled = |pixel: u32| {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 48, 32).unwrap();
        pixbuf.fill(pixel);
        pixbuf
    };
    assert!(applies_profiles(Some(&filled(0x17e7_18ff))));
    assert!(!applies_profiles(Some(&filled(0xe61e_1eff))));
    assert!(!applies_profiles(Some(&filled(0xffff_ffff))));
    assert!(!applies_profiles(Some(&filled(0))));
    assert!(!applies_profiles(None));
    // Stored is not applied, whatever the colours are.
    let stored = filled(0x17e7_18ff);
    assert!(stored.set_option("icc-profile", "AAAA"));
    assert!(!applies_profiles(Some(&stored)));
}

/// The loader of this machine is one of the two kinds, and the answer fits it.
#[test]
fn the_loader_here_stores_profiles_or_applies_them() {
    let shown = decode(SWAPPED, false);
    let stored = shown.option("icc-profile").is_some();
    let applied = pixels(&shown) != pixels(&decode(&without_profile(), false));
    println!("profiles: stored {stored}, applied {applied}");
    assert_ne!(stored, applied);
    assert_eq!(*WITHOUT_PROFILES, stored);
}

#[test]
fn a_filtered_jpeg_shows_the_same_picture_without_its_profile() {
    let plain = pixels(&decode(&without_profile(), false));
    for bytes in [SWAPPED.to_vec(), in_two_segments()] {
        let filtered = decode(&bytes, true);
        assert_eq!(filtered.option("icc-profile"), None);
        assert_eq!(pixels(&filtered), plain);
        if *WITHOUT_PROFILES {
            // The filter is what keeps it away, and it changes no colour.
            let whole = decode(&bytes, false);
            assert!(whole.option("icc-profile").is_some());
            assert_eq!(pixels(&whole), plain);
            let shown = Loader::new(PictureFormat::Jpeg).unwrap();
            let shown = shown.decode(&bytes).unwrap();
            assert_eq!(shown.option("icc-profile"), None);
            assert_eq!(pixels(&shown), plain);
        }
    }
}

/// Where the loader applies profiles, photos keep the colours they had.
#[test]
fn an_applied_profile_stays() {
    if *WITHOUT_PROFILES {
        println!("skipped: the loader here does not apply profiles");
        return;
    }
    for bytes in [SWAPPED.to_vec(), in_two_segments()] {
        let shown = Loader::new(PictureFormat::Jpeg).unwrap();
        assert!(applies_profiles(Some(&shown.decode(&bytes).unwrap())));
    }
}

#[test]
fn a_jpeg_that_cannot_be_followed_is_refused() {
    let broken = [&[0xFF, 0xD8, 0xFF, 0xD8][..], &SWAPPED[2..]].concat();
    let loader = Loader::with_type("image/jpeg", true).unwrap();
    let error = loader.decode(&broken).unwrap_err();
    assert!(error.matches(PixbufError::CorruptImage), "{error}");
    assert!(texture(broken, Some(PictureFormat::Jpeg)).is_err());
}

/// GTK leaves a JPEG with two components to gdk-pixbuf, which has no colours for
/// it either.
#[test]
fn a_jpeg_with_unusual_components_is_no_picture() {
    let mut bytes = in_two_segments();
    let frame = bytes
        .windows(3)
        .position(|bytes| bytes == [0xFF, 0xC0, 0])
        .unwrap();
    assert_eq!(bytes[frame + 9], 3);
    bytes[frame + 9] = 2;
    bytes[frame + 3] = 14;
    bytes.drain(frame + 16..frame + 19);
    assert!(texture(bytes, Some(PictureFormat::Jpeg)).is_err());
}

/// ICNS and QTIF files, whose loaders guess what is inside.
#[test]
fn containers_of_other_pictures_are_not_opened() {
    let mut icns = b"icns\0\0\0\0ic08\0\0\0\0".to_vec();
    icns.extend(SWAPPED);
    let mut qtif = u32::try_from(SWAPPED.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    qtif.extend(b"idat");
    qtif.extend(SWAPPED);
    // Looks like an icon too: 25 705 pictures.
    let mut both = b"\0\0\x01\0idat".to_vec();
    both.extend(SWAPPED);
    for bytes in [icns, qtif, both] {
        assert_eq!(other_type(&bytes), None);
        assert!(texture(bytes.clone(), None).is_err());
        let shown = super::super::load(bytes, OsStr::new("a.png"), &CancelToken::default());
        assert!(shown.is_err());
    }
    assert_eq!(other_type(SWAPPED), None);
    assert_eq!(other_type(b"\xff\xd8\0\xff\xe2"), None);
}

#[test]
fn simple_formats_without_a_name_are_still_read() {
    let pnm = b"P6\n2 1\n255\n\xff\0\0\0\0\xff".to_vec();
    let xpm =
        b"/* XPM */\nstatic char *a[] = {\n\"2 1 1 1\",\n\"a c #ff0000\",\n\"aa\"};\n".to_vec();
    let known: Vec<String> = Pixbuf::formats()
        .iter()
        .flat_map(gtk::gdk_pixbuf::PixbufFormat::mime_types)
        .map(|mime| mime.to_string())
        .collect();
    for bytes in [pnm, xpm] {
        let mime = other_type(&bytes).unwrap();
        if known.iter().any(|known| known == mime) {
            let pixbuf = Loader::for_other(&bytes).unwrap().decode(&bytes).unwrap();
            assert_eq!((pixbuf.width(), pixbuf.height()), (2, 1), "{mime}");
        }
    }
    assert_eq!(other_type(b"\0\0\x02\0\x01\0"), Some("image/x-icon"));
    assert_eq!(
        other_type(b"RIFF\0\0\0\0ACONLIST"),
        Some("application/x-navi-animation")
    );
    assert_eq!(other_type(b"\0\0\x02\0\0\0"), Some("image/x-tga"));
}

#[test]
fn a_cached_thumbnail_is_read_as_png_only() {
    let folder = std::env::temp_dir().join(format!("lcmd-door-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("a.png");
    let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 3, 2).unwrap();
    pixbuf.fill(0x1122_33ff);
    pixbuf
        .savev(&path, "png", &[("tEXt::Thumb::URI", "file:///a")])
        .unwrap();
    let read = cached_thumbnail(&path).unwrap();
    assert_eq!((read.width(), read.height()), (3, 2));
    assert_eq!(
        read.option("tEXt::Thumb::URI").as_deref(),
        Some("file:///a")
    );
    fs::write(&path, in_two_segments()).unwrap();
    assert!(cached_thumbnail(&path).is_err());
    assert!(cached_thumbnail(&folder.join("none.png")).is_err());
    fs::remove_dir_all(folder).unwrap();
}

/// What decodes the bytes of a picture and may stand elsewhere: the file, the
/// call, how often, and why.
const ALLOWED: &[(&str, &str, usize, &str)] = &[
    (
        "viewer/pictures.rs",
        "Pixbuf::from_",
        1,
        "from_bytes takes decoded pixels",
    ),
    (
        "operations/paste_content.rs",
        "read_texture",
        1,
        "an image lcmd itself put on the clipboard; those of others take the door",
    ),
];

/// Everything here takes the bytes of a picture and may guess its type.
const DECODERS: &[&str] = &[
    "PixbufLoader",
    "PixbufAnimation",
    "Pixbuf::from_",
    "Texture::from_",
    "Picture::for_file",
    "Image::from_file",
    "set_from_file",
    "read_texture",
];

fn count(folder: &Path, root: &Path, found: &mut BTreeMap<(String, &'static str), usize>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                count(&path, root, found);
            }
            continue;
        }
        if path.extension() != Some(OsStr::new("rs")) || name.ends_with("_tests.rs") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
        let file = path.strip_prefix(root).unwrap();
        let file = file.to_string_lossy().replace('\\', "/");
        for line in code
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
        {
            for decoder in DECODERS.iter().filter(|decoder| line.contains(**decoder)) {
                *found.entry((file.clone(), decoder)).or_default() += 1;
            }
        }
    }
}

#[test]
fn pictures_are_decoded_behind_the_door_only() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = BTreeMap::new();
    for root in [sources.join("src"), sources.join("../lcmd-gio/src")] {
        count(&root, &root, &mut found);
    }
    let door = "viewer/pictures/door.rs";
    assert!(found.contains_key(&(door.to_owned(), "PixbufLoader")));
    found.retain(|(file, _), _| file != door);
    let allowed: BTreeMap<_, _> = ALLOWED
        .iter()
        .map(|(file, call, times, _)| (((*file).to_owned(), *call), *times))
        .collect();
    assert_eq!(
        found, allowed,
        "decode pictures with `viewer::pictures::door`, or add the place to ALLOWED with a reason"
    );
}
