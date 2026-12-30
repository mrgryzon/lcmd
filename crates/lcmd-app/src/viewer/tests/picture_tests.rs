//! GUI tests of the picture formats that lcmd decodes itself (WebP, AVIF, JPEG
//! XL, BMP, ICO), of SVG drawings and of HEIC, for which the test systems have no
//! decoder: in the viewer, Quick View, full screen, thumbnails and archives.
//! With `LCMD_SHOT_DIR` they save screenshots.

use super::*;
use crate::tests::bitmaps;

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../lcmd-formats/tests/fixtures/image/",
            $name
        ))
        .to_vec()
    };
}

/// Two halves, blue and white, so that the edge between them shows how sharp
/// it is.
const DRAWING: &str = "<?xml version=\"1.0\"?>\n\
    <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"48\">\n\
    <rect width=\"64\" height=\"48\" fill=\"#ffffff\"/>\n\
    <rect width=\"32\" height=\"48\" fill=\"#1c71d8\"/>\n\
    <circle cx=\"32\" cy=\"24\" r=\"12\" fill=\"#e01b24\"/>\n</svg>\n";

/// The head of a HEIC file: enough to name the format and the size.
fn heic() -> Vec<u8> {
    fn boxed(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let length = u32::try_from(payload.len() + 8).unwrap();
        [&length.to_be_bytes()[..], &kind, payload].concat()
    }
    let size = [&[0; 4][..], &640_u32.to_be_bytes(), &480_u32.to_be_bytes()].concat();
    let properties = boxed(*b"iprp", &boxed(*b"ipco", &boxed(*b"ispe", &size)));
    let mut file = boxed(*b"ftyp", b"heic\0\0\0\0mif1heic");
    file.extend(boxed(*b"meta", &[&[0; 4][..], &properties].concat()));
    file
}

/// In the order of the panel; each has 64 by 48 pixels.
fn pictures() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("p1.webp", fixture!("lossy.webp")),
        ("p2.avif", fixture!("8bit-420.avif")),
        ("p3.jxl", fixture!("lossy.jxl")),
        ("p4.bmp", bitmaps::bmp()),
        ("p5.ico", bitmaps::ico()),
        ("p6.svg", DRAWING.as_bytes().to_vec()),
    ]
}

fn setup(work: &std::path::Path, _: &mut ConfigStore) {
    for (name, bytes) in pictures() {
        std::fs::write(work.join(name), bytes).unwrap();
    }
    std::fs::write(work.join("p7.heic"), heic()).unwrap();
    std::fs::write(work.join("p8.svg"), "<svg xmlns='x'><rect\nbroken").unwrap();
    std::fs::write(work.join("p9.xml"), "<note>\n<svg/>\n</note>\n").unwrap();
}

fn root(h: &Harness) -> gtk::Widget {
    h.viewer_window().expect("viewer").upcast()
}

fn label(root: &gtk::Widget, name: &str) -> String {
    find_named(root, name)
        .and_downcast::<gtk::Label>()
        .map(|label| label.text().to_string())
        .unwrap_or_default()
}

/// The sentence in place of a picture is a few lines of a readable width in the
/// middle of the page.
fn assert_readable_reason(h: &Harness) {
    Harness::pump(Duration::from_millis(300));
    let root = root(h);
    let label = find_named(&root, "viewer-image-error")
        .and_downcast::<gtk::Label>()
        .expect("the reason");
    let page = label
        .ancestor(gtk::ScrolledWindow::static_type())
        .expect("its page");
    let lines = label.layout().line_count();
    // The page, up to 480 (without margins 432) at the default text size.
    let width = page.width().min(480) - 48;
    let centre = label
        .compute_bounds(&page)
        .map_or(0.0, |bounds| bounds.x() + bounds.width() / 2.0);
    assert!(
        label.width() >= width - 2 && label.width() <= 480,
        "{} of {}",
        label.width(),
        page.width()
    );
    assert!((1..=4).contains(&lines), "{lines} lines");
    #[allow(clippy::cast_precision_loss)]
    let middle = page.width() as f32 / 2.0;
    assert!((centre - middle).abs() <= 2.0, "{centre} of {middle}");
}

/// Red, green and blue at a place given in parts of the picture.
fn colour(picture: &gtk::Picture, x: f64, y: f64) -> [u8; 3] {
    let texture = picture
        .paintable()
        .and_downcast::<gtk::gdk::Texture>()
        .expect("a texture");
    let mut downloader = gtk::gdk::TextureDownloader::new(&texture);
    downloader.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
    let (bytes, stride) = downloader.download_bytes();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = |part: f64, length: i32| (part * f64::from(length)) as usize;
    let offset = at(y, texture.height()) * stride + at(x, texture.width()) * 4;
    [bytes[offset], bytes[offset + 1], bytes[offset + 2]]
}

fn assert_picture(name: &str, picture: &gtk::Picture) {
    if name.ends_with("svg") {
        assert_eq!(colour(picture, 0.1, 0.5), [0x1c, 0x71, 0xd8], "{name}");
        assert_eq!(colour(picture, 0.9, 0.5), [255; 3], "{name}");
        return;
    }
    // Red grows to the right and green downwards.
    let ([left, top, blue], [right, bottom, _]) =
        (colour(picture, 0.1, 0.1), colour(picture, 0.9, 0.9));
    assert!(left < 60 && right > 190, "{name}: {left} {right}");
    assert!(top < 60 && bottom > 190, "{name}: {top} {bottom}");
    assert!((90..=165).contains(&blue), "{name}: {blue}");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_viewer_shows_every_picture_format() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picviewer", ViewerOpenIn::WindowOverlay, &setup);
    for (name, _) in pictures() {
        h.open(name);
        wait_for_picture(&h, name, 64);
        let root = root(&h);
        assert!(mode_active(&root, "viewer-mode-preview"), "{name}");
        let (_, picture) = image_widgets(&root);
        assert_eq!((picture.width(), picture.height()), (64, 48), "{name}");
        assert_picture(name, &picture);
        assert_eq!(label(&root, "viewer-status"), "Image 64 × 48", "{name}");
        for _ in 0..8 {
            nav_zoom_in(&root);
        }
        screenshot(&format!("viewer-{name}"));
        h.press(&["Escape"]);
        h.assert_closed("Esc closes the viewer");
    }
    // XML with a drawing somewhere in it is text.
    h.open("p9.xml");
    wait_for_file(&h, "p9.xml", "<note>");
    h.window.close();
}

fn nav_zoom_in(root: &gtk::Widget) {
    click_button(root, "Zoom in");
}

fn click_button(root: &gtk::Widget, tooltip: &str) {
    descendants(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.tooltip_text().as_deref() == Some(tooltip))
        .expect("a button")
        .emit_clicked();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_drawing_is_sharp_when_enlarged_and_shows_its_text() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picsvg", ViewerOpenIn::WindowOverlay, &setup);
    h.open("p6.svg");
    wait_for_picture(&h, "p6.svg", 64);
    let root = root(&h);
    let (_, picture) = image_widgets(&root);
    for _ in 0..5 {
        nav_zoom_in(&root);
    }
    let pixels = || {
        picture
            .paintable()
            .map_or(0, |paintable| paintable.intrinsic_width())
    };
    // 64 pixels, five steps of 1.25, one pixel of the drawing for each on screen.
    h.wait("drawn for the zoom", &|| pixels() == 195);
    assert_eq!(picture.width(), 195);
    assert_picture("p6.svg", &picture);
    assert_eq!(label(&root, "viewer-status"), "Image 64 × 48");

    // Its text, coloured as XML and with the Formatted view, and back.
    h.press(&["1"]);
    wait_for_file(&h, "p6.svg", "<svg xmlns=");
    assert!(mode_active(&root, "viewer-mode-text"));
    assert!(shown(&h, "viewer-mode-formatted"));
    screenshot("viewer-svg-text");
    find_named(&root, "viewer-mode-formatted")
        .and_downcast::<gtk::ToggleButton>()
        .unwrap()
        .emit_clicked();
    h.wait("formatted", &|| {
        mode_active(&root, "viewer-mode-formatted")
            && label(&root, "viewer-status").contains("formatted")
    });
    h.press(&["3"]);
    h.wait("the picture again", &|| shown(&h, "viewer-image-scroll"));
    assert_eq!(pixels(), 195);
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");

    // A drawing with an error shows its text and the reason.
    h.open("p8.svg");
    wait_for_file(&h, "p8.svg", "broken");
    let root = self::root(&h);
    assert!(mode_active(&root, "viewer-mode-text"));
    Harness::pump(Duration::from_millis(400));
    let status = label(&root, "viewer-status");
    assert!(status.ends_with("showing the text instead"), "{status}");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_picture_without_a_decoder_says_so_and_keeps_its_details() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picheic", ViewerOpenIn::WindowOverlay, &setup);
    h.open("p7.heic");
    h.wait("the reason", &|| shown(&h, "viewer-image-error"));
    let root = root(&h);
    let text = label(&root, "viewer-image-error");
    assert!(text.contains("HEIC") && text.contains("decoder"), "{text}");
    assert!(mode_active(&root, "viewer-mode-preview"));
    assert!(!shown(&h, "viewer-image-scroll") && !h.search_entry().is_mapped());
    assert_readable_reason(&h);
    screenshot("viewer-heic-no-decoder");
    // The keys go on working: the details, the bytes, and back.
    h.press(&["4"]);
    h.wait("the details", &|| {
        row_subtitle(&root, "metadata-field-image.dimensions").as_deref() == Some("640 × 480")
    });
    h.press(&["2"]);
    h.wait("the bytes", &|| mode_active(&root, "viewer-mode-hex"));
    h.press(&["3"]);
    h.wait("the reason again", &|| shown(&h, "viewer-image-error"));
    // Full screen and back: it is still the reason, not the bytes.
    h.press(&["F11"]);
    h.wait("full screen", &|| full_screen_holder(&h).is_some());
    assert!(shown(&h, "viewer-image-error"));
    assert_readable_reason(&h);
    h.press(&["Escape"]);
    h.wait("left full screen", &|| full_screen_holder(&h).is_none());
    assert!(shown(&h, "viewer-image-error"));
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_reason_is_readable_in_a_window_of_its_own() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picheicwindow", ViewerOpenIn::SeparateWindow, &setup);
    h.open("p7.heic");
    h.wait("the reason", &|| shown(&h, "viewer-image-error"));
    assert_readable_reason(&h);
    screenshot("viewer-window-heic-no-decoder");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_shows_every_picture_format() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picquick", ViewerOpenIn::WindowOverlay, &setup);
    h.select("p1.webp");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    // All are of one size: the picture of the file before stays until the next
    // one is decoded, so wait for a new one.
    let mut before = None;
    for (name, _) in pictures() {
        h.select(name);
        h.wait(name, &|| {
            let root = quick_view_root(&h);
            find_named(&root, "viewer-image")
                .and_downcast::<gtk::Picture>()
                .is_some_and(|picture| {
                    picture.is_mapped()
                        && picture.width() == 64
                        && picture
                            .paintable()
                            .is_some_and(|shown| Some(&shown) != before.as_ref())
                })
                && label(&root, "viewer-status") == "Image 64 × 48"
        });
        let (_, picture) = image_widgets(&quick_view_root(&h));
        assert_picture(name, &picture);
        before = picture.paintable();
    }
    // No decoder: the details, with the reason in full under them.
    h.select("p7.heic");
    h.wait("the reason and the details", &|| {
        let root = quick_view_root(&h);
        label(&root, "viewer-status").contains("HEIC")
            && row_subtitle(&root, "metadata-field-image.dimensions").as_deref()
                == Some("640 × 480")
    });
    let status = find_named(&quick_view_root(&h), "viewer-status")
        .and_downcast::<gtk::Label>()
        .unwrap();
    Harness::pump(Duration::from_millis(300));
    assert!(!status.layout().is_ellipsized() && status.layout().line_count() > 1);
    screenshot("quick-view-heic-no-decoder");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_slideshow_steps_through_every_picture_format() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picslides", ViewerOpenIn::WindowOverlay, &setup);
    h.open("p1.webp");
    wait_for_picture(&h, "p1.webp", 64);
    h.press(&["F11"]);
    h.wait("full screen", &|| full_screen_holder(&h).is_some());
    for (name, _) in &pictures()[1..] {
        h.press(&["n"]);
        wait_for_picture(&h, name, 64);
        let (_, picture) = image_widgets(&root(&h));
        assert_picture(name, &picture);
    }
    h.press(&["n"]);
    h.wait("the reason", &|| {
        h.viewer_title().ends_with("p7.heic") && shown(&h, "viewer-image-error")
    });
    let text = label(&root(&h), "viewer-image-error");
    assert!(text.contains("HEIC"), "{text}");
    assert_readable_reason(&h);
    screenshot("full-screen-heic-no-decoder");
    h.press(&["p"]);
    wait_for_picture(&h, "p6.svg", 64);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_viewer_shows_photos_upright_in_a_folder_and_an_archive() {
    use crate::tests::turned;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picturned", ViewerOpenIn::WindowOverlay, &|work, _| {
        for (name, bytes) in turned::fixtures() {
            std::fs::write(work.join(name), bytes).unwrap();
        }
        crate::tests::test_input::write_zip(&work.join("zarc.zip"), &turned::fixtures());
    });
    let check = || {
        for (name, _) in turned::fixtures() {
            h.open(name);
            wait_for_picture(&h, name, 48);
            let root = root(&h);
            let (_, picture) = image_widgets(&root);
            assert_eq!(turned::shown_quarters(&picture), "RGBW", "{name}");
            assert_eq!(label(&root, "viewer-status"), "Image 48 × 32", "{name}");
            h.press(&["Escape"]);
            h.assert_closed("Esc closes the viewer");
        }
    };
    check();

    // The user's own turn is on top: the fitted picture stands on end.
    h.open("turned-6.jpg");
    wait_for_picture(&h, "turned-6.jpg", 48);
    let (_, picture) = image_widgets(&root(&h));
    let canvas = picture.parent().expect("the canvas");
    assert_eq!(canvas.size_request(), (48, 32));
    screenshot("viewer-turned");
    click_button(&root(&h), "Rotate");
    h.wait("rotated", &|| canvas.size_request() == (32, 48));
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");

    h.select("turned-6.jpg");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("quick view", &|| {
        label(&quick_view_root(&h), "viewer-status") == "Image 48 × 32"
    });
    let (_, picture) = image_widgets(&quick_view_root(&h));
    h.wait("its picture", &|| picture.paintable().is_some());
    assert_eq!(turned::shown_quarters(&picture), "RGBW");
    screenshot("quick-view-turned");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);

    h.window
        .dispatch(lcmd_core::Msg::SetViewMode("thumbnails".into()));
    let pictures = turned::fixtures().len();
    h.wait("thumbnails", &|| thumbnails(&h) == pictures);
    screenshot("thumbnails-turned");

    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("inside the archive", &|| h.selected_name() != "zarc.zip");
    h.wait("thumbnails in the archive", &|| thumbnails(&h) == pictures);
    h.window
        .dispatch(lcmd_core::Msg::SetViewMode("full".into()));
    check();
    h.window.close();
}

/// How many tiles of the active panel show a thumbnail (not a themed icon).
fn thumbnails(h: &Harness) -> usize {
    let panel = h.window.panel(h.window.active());
    descendants(panel.grid().upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Image>().ok())
        .filter(|image| {
            image
                .paintable()
                .is_some_and(|paintable| paintable.is::<gtk::gdk::Texture>())
        })
        .count()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn thumbnails_and_the_viewer_in_a_folder_and_an_archive() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("picthumbs", ViewerOpenIn::WindowOverlay, &|work, store| {
        setup(work, store);
        crate::tests::test_input::write_zip(&work.join("zarc.zip"), &pictures());
    });
    h.window
        .dispatch(lcmd_core::Msg::SetViewMode("thumbnails".into()));
    // HEIC, the broken drawing and the other files keep their icons.
    h.wait("thumbnails in the folder", &|| {
        thumbnails(&h) == pictures().len()
    });
    Harness::pump(Duration::from_millis(800));
    assert_eq!(thumbnails(&h), pictures().len());
    screenshot("thumbnails-picture-formats");

    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("inside the archive", &|| h.selected_name() != "zarc.zip");
    h.wait("thumbnails in the archive", &|| {
        thumbnails(&h) == pictures().len()
    });
    for (name, _) in pictures() {
        h.open(name);
        wait_for_picture(&h, name, 64);
        let (_, picture) = image_widgets(&root(&h));
        assert_picture(name, &picture);
        h.press(&["Escape"]);
        h.assert_closed("Esc closes the viewer");
    }
    h.window.close();
}
