//! Pictures and icons of skins: what is read, what is refused and why.
#![allow(clippy::assert_is_empty)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use super::picture::{self, BACKGROUND, BUTTON, ICON, Kind};
use super::veil::{self, Surface};
use super::*;

/// The header of a PNG picture; nothing decodes it here.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    data.extend(width.to_be_bytes());
    data.extend(height.to_be_bytes());
    data.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    data
}

/// The start of a JPEG picture: an application segment, then the frame.
fn jpeg(before: &[u8], width: u16, height: u16) -> Vec<u8> {
    let mut data = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0];
    data.extend_from_slice(before);
    data.extend([0xff, 0xc0, 0, 17, 8]);
    data.extend(height.to_be_bytes());
    data.extend(width.to_be_bytes());
    data.extend([3; 10]);
    data
}

fn svg(body: &str) -> Vec<u8> {
    format!("<svg xmlns='http://www.w3.org/2000/svg' width='32' height='24'>{body}</svg>")
        .into_bytes()
}

#[test]
fn the_kind_is_told_by_the_content_and_the_size_by_the_header() {
    for (data, kind, size) in [
        (png(640, 480), Kind::Png, (640, 480)),
        (jpeg(&[], 33, 44), Kind::Jpeg, (33, 44)),
        (svg("<rect width='1' height='1'/>"), Kind::Svg, (32, 24)),
    ] {
        let checked = picture::check(data, BACKGROUND).unwrap();
        assert_eq!(
            (checked.kind, (checked.width, checked.height)),
            (kind, size)
        );
    }
    for (root, size) in [
        ("viewBox='0 0 10.5 20'", (11, 20)),
        ("width='100%' height='100%' viewBox='0,0,7,8'", (7, 8)),
        ("width='1in' height='9pt'", (96, 12)),
        ("width='48px' height='48'", (48, 48)),
    ] {
        let data = format!("<?xml version='1.0' encoding='UTF-8'?>\n<!-- a --><svg {root}/>");
        let checked = picture::check(data.into_bytes(), BACKGROUND).unwrap();
        assert_eq!((checked.width, checked.height), size, "{root}");
    }
}

#[test]
fn large_and_damaged_pictures_are_refused_before_decoding() {
    for (data, limits, why) in [
        // A bomb: a tiny file that states an enormous picture.
        (png(60_000, 60_000), BACKGROUND, "too large"),
        (png(8193, 1), BACKGROUND, "too large"),
        (png(5000, 5000), BACKGROUND, "too large"),
        (png(513, 16), BUTTON, "too large"),
        (jpeg(&[], 65_000, 65_000), BACKGROUND, "too large"),
        (png(0, 10), BACKGROUND, "damaged"),
        (png(10, 10)[..20].to_vec(), BACKGROUND, "damaged"),
        (
            b"\x89PNG\r\n\x1a\n\0\0\0\x04tEXtabcdIHDR".to_vec(),
            BACKGROUND,
            "damaged",
        ),
        // Fill bytes before a marker: what a reader that took them for a
        // segment would skip is what libjpeg reads.
        (jpeg(&[0xff, 0xff, 0xff, 0xd9], 8, 8), BACKGROUND, "damaged"),
        (jpeg(&[0xff, 0xd8], 8, 8), BACKGROUND, "damaged"),
        (vec![0xff, 0xd8, 0xff, 0xda, 0, 2], BACKGROUND, "damaged"),
        (
            vec![0; usize::try_from(BUTTON.bytes).unwrap() + 1],
            BUTTON,
            "1024 KiB",
        ),
        (
            svg(&" ".repeat(usize::try_from(ICON.svg_bytes).unwrap())),
            ICON,
            "256 KiB",
        ),
        (b"GIF89a".to_vec(), BACKGROUND, "not a PNG, JPEG or SVG"),
        (
            b"\x1f\x8b\x08\0".to_vec(),
            BACKGROUND,
            "not a PNG, JPEG or SVG",
        ),
        (
            b"<svg width='100000' height='100000'/>".to_vec(),
            BACKGROUND,
            "too large",
        ),
    ] {
        let reason = picture::check(data, limits).unwrap_err();
        assert!(reason.contains(why), "{why}: {reason}");
    }
    // Fill bytes before the frame are read past.
    let filled = picture::check(jpeg(&[0xff, 0xff], 8, 9), BACKGROUND).unwrap();
    assert_eq!((filled.width, filled.height), (8, 9));
}

/// GTK reads gray, colour and CMYK itself and hands anything else on.
#[test]
fn a_jpeg_has_one_three_or_four_components() {
    for components in 0..=5 {
        let mut data = jpeg(&[], 8, 8);
        let at = data.len() - 10;
        data[at] = components;
        let checked = picture::check(data, BACKGROUND);
        assert_eq!(checked.is_ok(), [1, 3, 4].contains(&components));
    }
}

#[test]
fn an_svg_that_reaches_outside_is_refused() {
    let many_uses = "<use href='#a'/>".repeat(33);
    let deep = format!("{}{}", "<g>".repeat(70), "</g>".repeat(70));
    let attempts: Vec<Vec<u8>> = [
        "<image href='/etc/passwd'/>",
        "<image xlink:href='data:image/png;base64,AAAA'/>",
        "<feImage href='x.png'/>",
        "<use href='other.svg#a'/>",
        "<use xlink:href='file:///etc/passwd#a'/>",
        "<use x:href='http://example.invalid/a.svg'/>",
        "<use href='&#47;etc/passwd'/>",
        "<rect fill='url(other.svg#a)'/>",
        "<rect fill=\"url( 'http://example.invalid/a' )\"/>",
        "<rect fill='url(&#x2e;./a.svg#b)'/>",
        "<rect fill='\\75rl(/etc/passwd)'/>",
        "<rect style='fill: u\\72l(a.svg)'/>",
        "<style>@import 'a.css';</style>",
        "<style>rect { fill: url(a.svg#x) }</style>",
        "<style>rect { fill: u<!-- -->rl(a.svg#x) }</style>",
        "<style><![CDATA[rect { fill: url(data:image/svg+xml,x) }]]></style>",
        "<style>@\\69mport 'a.css';</style>",
        "<a href='https://example.invalid/'/>",
        "<g xml:base='file:///etc/'/>",
        "<script>x()</script>",
        "<foreignObject/>",
        "<xi:include href='#a' xmlns:xi='http://www.w3.org/2001/XInclude'/>",
        "<marker/>",
        "<rect fill='&unknown;'/>",
        "<rect fill=red/>",
        "<g>",
        &many_uses,
        &deep,
    ]
    .iter()
    .map(|body| svg(body))
    .chain(
        [
            "<!DOCTYPE svg SYSTEM 'http://example.invalid/x.dtd'><svg width='1' height='1'/>",
            "<!DOCTYPE svg [<!ENTITY a SYSTEM 'file:///etc/passwd'>]><svg width='1' height='1'>&a;</svg>",
            "<?xml-stylesheet href='a.css'?><svg width='1' height='1'/>",
            "<?xml version='1.0' encoding='UTF-7'?><svg width='1' height='1'/>",
            "<html/>",
            "<svg/>",
            "<svg width='2em' height='1'/>",
            "<svg width='-1' height='1'/>",
            "<svg width='1' height='1'/><svg/>",
            "<svg width='1' height='1'>",
        ]
        .iter()
        .map(|text| text.as_bytes().to_vec()),
    )
    .collect();
    for data in attempts {
        let shown = String::from_utf8_lossy(&data).into_owned();
        assert!(picture::check(data, BACKGROUND).is_err(), "{shown}");
    }
    // What stays inside the document is fine, and an editor's attributes.
    let fine = svg(
        "<defs><linearGradient id='g'/></defs><style>a { fill: url(#g) }</style>\
         <rect fill='url(#g)' inkscape:export-filename='C:\\a.png'/>\
         <use xlink:href='#g'/><text>url(x) \\ &amp; &#65;</text>",
    );
    picture::check(fine, BACKGROUND).unwrap();
}

proptest::proptest! {
    #[test]
    fn arbitrary_bytes_never_panic(
        start in proptest::sample::select(vec![
            b"".to_vec(),
            b"\x89PNG\r\n\x1a\n".to_vec(),
            b"\xff\xd8\xff".to_vec(),
            b"<svg width='1' height='1'>".to_vec(),
        ]),
        rest in "([<>&;/'\"=! \\[\\]?a-z0-9#()-]|\\PC){0,60}",
        bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..60),
    ) {
        for tail in [rest.into_bytes(), bytes] {
            let _ = picture::check([start.clone(), tail].concat(), BACKGROUND);
        }
    }
}

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn load_from(folder: &Path, name: &str, builtins: &[Builtin], resources: &dyn Resources) -> Loaded {
    load(
        name,
        Sources {
            folder,
            builtins,
            desktop: &NoDesktopLook,
            resources,
        },
    )
}

fn custom(folder: &Path, name: &str) -> Loaded {
    load_from(folder, name, &[], &NoResources)
}

fn says(loaded: &Loaded, what: &str) {
    assert!(
        loaded.messages.iter().any(|message| message.contains(what)),
        "{what}: {:?}",
        loaded.messages
    );
}

#[test]
fn pictures_are_read_for_light_and_dark() {
    let root = tempfile::tempdir().unwrap();
    let skin = root.path().join("p");
    write(
        &skin.join("skin.toml"),
        b"[images]\nwindow = 'w.png'\nfile_list = { file = 'sub/l.svg', place = 'tile' }\n\
          file_list_veil = 0.5\nbutton = 'b.svg'\nbutton_edges = 9\n\
          [images.dark]\nwindow = 'n.png'\nfile_list_veil = 1\n",
    );
    for name in ["w.png", "n.png"] {
        write(&skin.join(name), &png(64, 64));
    }
    for name in ["sub/l.svg", "b.svg"] {
        write(&skin.join(name), &svg(""));
    }
    let loaded = custom(root.path(), "p");
    assert!(loaded.messages.is_empty(), "{:?}", loaded.messages);
    assert_eq!(loaded.pictures.len(), 6);
    let at = |mode, slot| &loaded.pictures[&(mode, slot)];
    assert_eq!(at(Mode::Light, Slot::Window).name, "p/w.png");
    assert_eq!(at(Mode::Dark, Slot::Window).name, "p/n.png");
    assert_eq!(at(Mode::Dark, Slot::FileList).place, Place::Tile);
    assert_eq!(
        loaded.skin.images.light.veils[&Slot::FileList].to_bits(),
        0.5_f64.to_bits()
    );
    assert_eq!(
        loaded.skin.images.dark.veils[&Slot::FileList].to_bits(),
        1.0_f64.to_bits()
    );
    assert_eq!(loaded.skin.images.dark.edges, Some(9));
    assert!(
        loaded
            .watch
            .contains(&skin.canonicalize().unwrap().join("sub"))
    );

    // A changed picture makes another skin.
    write(&skin.join("w.png"), &png(65, 64));
    assert_ne!(custom(root.path(), "p"), loaded);
}

#[test]
fn a_bad_picture_is_left_out_and_the_rest_stays() {
    let root = tempfile::tempdir().unwrap();
    let skin = root.path().join("p");
    write(&root.path().join("secret.png"), &png(8, 8));
    write(&skin.join("big.png"), &png(30_000, 30_000));
    write(&skin.join("text.png"), b"hello");
    write(&skin.join("out.svg"), &svg("<image href='../secret.png'/>"));
    write(&skin.join("ok.png"), &png(8, 8));
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.path().join("secret.png"), skin.join("link.png")).unwrap();
    write(
        &skin.join("skin.toml"),
        b"accent = '#c0448a'\n[images]\nwindow = 'big.png'\nheaderbar = 'text.png'\n\
          file_list = 'out.svg'\nbutton = '../secret.png'\nbutton_hover = 'link.png'\n\
          button_pressed = 'ok.png'\n",
    );
    let loaded = custom(root.path(), "p");
    assert!(loaded.skin.accent.is_some());
    let slots: Vec<_> = loaded.pictures.keys().map(|(_, slot)| *slot).collect();
    assert_eq!(slots, [Slot::ButtonPressed, Slot::ButtonPressed]);
    says(&loaded, "p/big.png is not used: at 30000 \u{d7} 30000");
    says(&loaded, "p/text.png is not used: it is not a PNG");
    says(&loaded, "p/out.svg is not used: it has the element");
    says(
        &loaded,
        "p/../secret.png is not used: it is not a file inside",
    );
    says(&loaded, "p/link.png is not used");
    assert_eq!(loaded.messages.len(), 5, "{:?}", loaded.messages);
}

#[test]
fn a_style_sheet_may_load_checked_pictures_only() {
    let root = tempfile::tempdir().unwrap();
    for (name, data) in [("bomb", png(40_000, 40_000)), ("fine", png(4, 4))] {
        let skin = root.path().join(name);
        write(&skin.join("a.png"), &data);
        write(
            &skin.join("skin.css"),
            b"button { background-image: url(a.png); }",
        );
    }
    let fine = custom(root.path(), "fine");
    assert_eq!(fine.style_sheets.len(), 1, "{:?}", fine.messages);
    let bomb = custom(root.path(), "bomb");
    assert!(bomb.style_sheets.is_empty());
    says(&bomb, "bomb/skin.css is not used: a.png: at 40000");
}

fn names(icons: &IconSet) -> Vec<String> {
    let mut names: Vec<_> = icons
        .files
        .iter()
        .map(|file| format!("{}/{}", file.dir, file.name))
        .collect();
    names.sort();
    names
}

#[test]
fn icons_without_an_index_are_a_scalable_theme() {
    let root = tempfile::tempdir().unwrap();
    let icons = root.path().join("i/icons");
    write(&icons.join("folder.svg"), &svg(""));
    write(&icons.join("actions/go-up-symbolic.svg"), &svg(""));
    write(&icons.join("actions/text-x-generic.png"), &png(48, 48));
    write(&icons.join("README.md"), b"ignored");
    write(&icons.join("bad.svg"), &svg("<script/>"));
    write(&icons.join("huge.png"), &png(4000, 4000));
    write(&icons.join("wrong.png"), &svg(""));
    write(&root.path().join("outside.svg"), &svg(""));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.path().join("outside.svg"), icons.join("out.svg")).unwrap();
        std::os::unix::fs::symlink(root.path(), icons.join("up")).unwrap();
        std::os::unix::fs::symlink("folder.svg", icons.join("alias.svg")).unwrap();
    }
    let loaded = custom(root.path(), "i");
    let mut expected = vec![
        "l0/actions/go-up-symbolic.svg",
        "l0/actions/text-x-generic.png",
        "l0/plain/folder.svg",
    ];
    if cfg!(unix) {
        expected.push("l0/plain/alias.svg");
    }
    expected.sort_unstable();
    assert_eq!(names(&loaded.icons), expected, "{:?}", loaded.messages);
    says(&loaded, "i/icons/bad.svg is not used");
    says(&loaded, "i/icons/huge.png is not used: at 4000");
    says(&loaded, "i/icons/wrong.png is not used: its content");

    let index = loaded.icons.index("Adwaita,x\n[Evil]");
    assert!(index.contains("Inherits=Adwaitax[Evil]\n"), "{index}");
    assert!(index.contains("[l0/plain]"), "{index}");
    let target = tempfile::tempdir().unwrap();
    loaded
        .icons
        .write(target.path(), "theme", "Adwaita")
        .unwrap();
    assert!(target.path().join("theme/index.theme").is_file());
    assert!(target.path().join("theme/l0/plain/folder.svg").is_file());
}

#[test]
fn an_index_theme_says_which_folders_count_and_never_names_outer_ones() {
    let root = tempfile::tempdir().unwrap();
    let icons = root.path().join("i/icons");
    write(
        &icons.join("index.theme"),
        b"[Icon Theme]\nDirectories=16/places,../../x,/etc\nInherits=Evil\n\
          [16/places]\nSize=16\nType=Fixed\n[../../x]\nSize=16\n[/etc]\nSize=16\n",
    );
    write(&icons.join("16/places/folder.svg"), &svg(""));
    write(&icons.join("unlisted/folder.svg"), &svg(""));
    let loaded = custom(root.path(), "i");
    assert_eq!(names(&loaded.icons), ["l0/16/places/folder.svg"]);
    let index = loaded.icons.index("Adwaita");
    assert!(index.contains("Directories=l0/16/places\n"), "{index}");
    assert!(index.contains("Size=16\n") && index.contains("Type=Fixed"));
    assert!(!index.contains("..") && !index.contains("etc") && !index.contains("Evil"));
}

#[test]
fn too_many_icons_are_cut_off() {
    let root = tempfile::tempdir().unwrap();
    for number in 0..=icons::MAX_ICONS {
        write(
            &root.path().join(format!("i/icons/a{number}.svg")),
            &svg(""),
        );
    }
    let loaded = custom(root.path(), "i");
    assert_eq!(loaded.icons.files.len(), icons::MAX_ICONS);
    says(&loaded, "too many or too large icons");
}

struct Table(BTreeMap<&'static str, Vec<u8>>);

impl Resources for Table {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.0.get(path).cloned()
    }

    fn entries(&self, path: &str) -> Vec<String> {
        let prefix = format!("{}/", path.trim_end_matches('/'));
        let mut names: Vec<String> = self
            .0
            .keys()
            .filter_map(|key| key.strip_prefix(&prefix))
            .map(|rest| match rest.split_once('/') {
                Some((folder, _)) => format!("{folder}/"),
                None => rest.to_owned(),
            })
            .collect();
        names.dedup();
        names
    }
}

#[test]
fn built_in_skins_and_bases_bring_pictures_and_icons() {
    const BUILTIN: [Builtin; 1] = [Builtin {
        id: "test",
        name: "Test",
        toml: "[images]\nwindow = 'w.png'\nheaderbar = 'h.png'",
        css: None,
        resources: Some("/skins/test"),
    }];
    let resources = Table(BTreeMap::from([
        ("/skins/test/w.png", png(8, 8)),
        ("/skins/test/h.png", png(8, 8)),
        ("/skins/test/icons/folder.svg", svg("")),
        ("/skins/test/icons/go-up.svg", svg("")),
    ]));
    let root = tempfile::tempdir().unwrap();
    let skin = root.path().join("own");
    write(
        &skin.join("skin.toml"),
        b"base = 'test'\n[images]\nwindow = 'mine.png'",
    );
    write(&skin.join("mine.png"), &png(9, 9));
    write(&skin.join("icons/places/folder.svg"), &svg(""));
    let loaded = load_from(root.path(), "own", &BUILTIN, &resources);
    assert!(loaded.messages.is_empty(), "{:?}", loaded.messages);
    assert_eq!(
        loaded.pictures[&(Mode::Light, Slot::Window)].name,
        "own/mine.png"
    );
    assert_eq!(
        loaded.pictures[&(Mode::Light, Slot::Headerbar)].name,
        "test/h.png"
    );
    // The upper folder icon replaces the base's.
    assert_eq!(
        names(&loaded.icons),
        ["l0/plain/go-up.svg", "l1/places/folder.svg"]
    );
}

fn gray(level: u8) -> Color {
    Color::rgb(level, level, level)
}

#[test]
fn the_veil_is_what_the_picture_needs() {
    let view = Surface {
        background: Color::WHITE,
        tint: None,
    };
    let need = |samples: &[Color], text| veil::minimum_veil(samples, view, text);
    // Nothing to hide.
    assert_eq!(need(&[Color::WHITE], Color::BLACK), Some(0.0));
    // Black areas under black text need the most.
    let black = need(&[Color::BLACK], Color::BLACK).unwrap();
    assert!((0.4..0.6).contains(&black), "{black}");
    let soft = need(&[Color::BLACK], gray(100)).unwrap();
    // Gray 100 needs a background of luminance 0.75, which is level 224.
    assert!((0.87..0.9).contains(&soft), "{soft}");
    // Text that fails without any picture is not the picture's fault.
    assert_eq!(need(&[Color::BLACK], gray(200)), None);
    // Fully transparent areas show the background.
    let clear = Color {
        alpha: 0,
        ..Color::BLACK
    };
    assert_eq!(need(&[clear], Color::BLACK), Some(0.0));
}

#[test]
fn the_extremes_of_a_picture_are_its_lightest_and_darkest_areas() {
    // 8×8: a black left half, a white right half.
    let rgba: Vec<u8> = (0..64)
        .flat_map(|at| {
            let level = if at % 8 < 4 { 0 } else { 255 };
            [level, level, level, 255]
        })
        .collect();
    let all = veil::extremes(&rgba, 32, (0, 0, 8, 8));
    assert!(all.contains(&Color::BLACK) && all.contains(&Color::WHITE));
    let left = veil::extremes(&rgba, 32, (0, 0, 4, 8));
    assert!(left.iter().all(|color| *color == Color::BLACK));
    assert!(veil::extremes(&rgba, 32, (0, 0, 0, 0)).is_empty());
}

proptest::proptest! {
    #[test]
    fn under_the_computed_veil_every_sample_is_readable(
        levels in proptest::collection::vec(proptest::num::u8::ANY, 1..20),
        background in proptest::sample::select(vec![0_u8, 30, 230, 255]),
    ) {
        let background = gray(background);
        let text = Color::text_on(&[background]);
        let samples: Vec<Color> = levels.iter().map(|level| gray(*level)).collect();
        let surface = Surface { background, tint: None };
        let veil = veil::minimum_veil(&samples, surface, text).unwrap();
        for sample in &samples {
            let under = sample.over(background).mix(background, veil);
            proptest::prop_assert!(text.contrast(under) >= color::TEXT_CONTRAST);
        }
    }
}
