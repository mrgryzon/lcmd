#![allow(clippy::assert_is_empty)]

use proptest::prelude::*;

use super::scale_to_cover;
use crate::appearance::skin::css::{PictureCss, Pictures, picture_rules, restyles};
use crate::appearance::skin::images::Place;

fn gray(values: &[u8]) -> Vec<u8> {
    values.iter().flat_map(|&v| [v, v, v, 255]).collect()
}

/// The first colour channel of every pixel.
fn values(pixels: &[u8]) -> Vec<u8> {
    pixels.iter().step_by(4).copied().collect()
}

#[test]
fn the_same_size_is_copied_with_colours_swapped_and_multiplied() {
    let source = [200, 100, 50, 255, 200, 100, 50, 51];
    assert_eq!(
        scale_to_cover(&source, (2, 1, 8), (2, 1), 1.0),
        [50, 100, 200, 255, 10, 20, 40, 51]
    );
    assert_eq!(
        scale_to_cover(&source[..4], (1, 1, 4), (1, 1), 0.2),
        [10, 20, 40, 51]
    );
}

#[test]
fn what_sticks_out_is_cut_off_on_both_sides_alike() {
    let wide = gray(&[10, 20, 30, 40]);
    assert_eq!(
        values(&scale_to_cover(&wide, (4, 1, 16), (2, 1), 1.0)),
        [20, 30]
    );
    assert_eq!(
        values(&scale_to_cover(&wide, (1, 4, 4), (1, 2), 1.0)),
        [20, 30]
    );
}

#[test]
fn shrinking_averages_what_a_pixel_covers() {
    // Stripes one pixel wide become even gray, not one of the stripes.
    let stripes = gray(&[0, 200, 0, 200, 0, 200, 0, 200]);
    assert_eq!(
        values(&scale_to_cover(&stripes, (4, 2, 16), (2, 1), 1.0)),
        [100, 100]
    );
}

#[test]
fn enlarging_goes_smoothly_between_the_pixels() {
    let two = gray(&[0, 200]);
    let row = values(&scale_to_cover(&two, (2, 1, 8), (8, 4), 1.0));
    assert_eq!(row[..8], [0, 0, 25, 75, 125, 175, 200, 200]);
}

#[test]
fn rows_may_be_padded_and_bad_sizes_give_nothing() {
    let padded = [1, 1, 1, 255, 9, 9, 9, 9, 3, 3, 3, 255];
    assert_eq!(
        values(&scale_to_cover(&padded, (1, 2, 8), (1, 2), 1.0)),
        [1, 3]
    );
    assert!(scale_to_cover(&padded, (2, 2, 8), (1, 1), 1.0).is_empty());
    assert!(scale_to_cover(&padded, (1, 1, 4), (0, 5), 1.0).is_empty());
    assert!(scale_to_cover(&[], (0, 0, 0), (5, 5), 1.0).is_empty());
}

#[test]
fn what_the_program_draws_is_left_out_of_the_sheet() {
    let picture = |uri: Option<&str>| PictureCss {
        uri: uri.map(str::to_owned),
        place: Place::Cover,
        veil: 0.5,
    };
    let mut css = String::new();
    picture_rules(
        &mut css,
        &Pictures {
            window: Some(picture(Some("data:w"))),
            file_list: Some(picture(None)),
            window_drawn: true,
            ..Pictures::default()
        },
    );
    assert!(
        css.contains("url(\"data:w\")"),
        "other windows keep theirs: {css}"
    );
    assert!(css.contains("window.background.lcmd-main-window { background-image: none; }"));
    assert!(
        css.contains(
            ".lcmd-file-list { background-color: @view_bg_color; background-image: none; }"
        )
    );
}

#[test]
fn rules_for_a_widget_itself_are_told_from_rules_for_its_content() {
    let names = ["window", ".background"];
    for sheet in [
        "window { color: red; }",
        "a { } window.csd:backdrop{}",
        "headerbar, .background { }",
        "@define-color x red; window.lcmd-main-window > headerbar, window { }",
        "/* { */ dialog-host > .background { }",
    ] {
        assert!(restyles(sheet, &names), "{sheet}");
    }
    for sheet in [
        "",
        "windowcontrols > button { }",
        "window headerbar { box-shadow: 0 0 @window_fg_color; }",
        ".background-x, .window { }",
        "/* window { } */ button { }",
    ] {
        assert!(!restyles(sheet, &names), "{sheet}");
    }
    assert!(restyles(
        ".lcmd-file-list:focus-within { }",
        &[".lcmd-file-list"]
    ));
    assert!(!restyles(
        ".lcmd-file-list columnview { }",
        &[".lcmd-file-list"]
    ));
}

proptest! {
    #[test]
    fn a_plain_picture_stays_plain_at_any_size(
        source_width in 1_usize..40, source_height in 1_usize..40,
        width in 1_usize..80, height in 1_usize..80,
        pixel in any::<[u8; 3]>(),
    ) {
        let source: Vec<u8> = [pixel[0], pixel[1], pixel[2], 255]
            .repeat(source_width * source_height);
        let out = scale_to_cover(
            &source,
            (source_width, source_height, source_width * 4),
            (width, height),
            1.0,
        );
        prop_assert_eq!(out.len(), width * height * 4);
        for got in out.as_chunks::<4>().0 {
            for (got, want) in got.iter().zip([pixel[2], pixel[1], pixel[0], 255]) {
                prop_assert!(got.abs_diff(want) <= 1, "{} for {}", got, want);
            }
        }
    }
}
