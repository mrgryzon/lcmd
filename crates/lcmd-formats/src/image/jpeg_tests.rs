//! The filter against a second reading of libjpeg's `jdmarker.c` that has the
//! whole file at hand, and the shapes of files that libjpeg takes.

use std::ops::Range;

use proptest::prelude::*;

use super::{Broken, ProfileFilter, is_jpeg, without_profiles};

const PHOTO: &[u8] = include_bytes!("../../tests/fixtures/image/turned-6.jpg");

/// The APP2 segments that libjpeg would save (with the FFs before each), and
/// whether it reads the file up to its end or the end of the picture.
fn app2(file: &[u8]) -> (Vec<Range<usize>>, bool) {
    let mut found = Vec::new();
    if !is_jpeg(file) {
        return (found, true);
    }
    let (mut at, mut scan, mut scans) = (2, false, 0);
    loop {
        // next_marker: up to an FF, over all FFs, again after a zero.
        while file.get(at).is_some_and(|&byte| byte != 0xFF) {
            at += 1;
        }
        let start = at;
        while file.get(at) == Some(&0xFF) {
            at += 1;
        }
        let Some(&code) = file.get(at) else {
            return (found, true);
        };
        at += 1;
        match code {
            0 | 1 | 0xD0..=0xD7 => continue,
            2..=0xBF if scan => continue,
            0xD9 => return (found, scans > 0),
            2..=0xBF | 0xD8 | 0xC5..=0xC8 | 0xCD..=0xCF | 0xDE | 0xDF | 0xF0..=0xFD => {
                return (found, false);
            }
            _ => {}
        }
        scan = code == 0xDA;
        scans += usize::from(scan);
        let Some(length) = file.get(at..at + 2) else {
            if code == 0xE2 {
                found.push(start..file.len());
            }
            return (found, true);
        };
        let length = usize::from(length[0]) << 8 | usize::from(length[1]);
        if length < 2 && matches!(code, 0xC0..=0xCC | 0xDA..=0xDB | 0xDD) {
            return (found, false);
        }
        let end = (at + length.max(2)).min(file.len());
        if code == 0xE2 {
            found.push(start..end);
        }
        at = end;
    }
}

fn filtered(file: &[u8], cuts: &[usize]) -> Result<Vec<u8>, Broken> {
    let mut kept = Vec::new();
    let mut filter = ProfileFilter::default();
    let mut rest = file;
    let mut cuts = cuts.iter().cycle();
    let mut keep = |piece: &[u8]| {
        assert_ne!(piece.len(), 0);
        kept.extend_from_slice(piece);
        Ok(())
    };
    while !rest.is_empty() {
        let cut = cuts.next().map_or(rest.len(), |&cut| cut.min(rest.len()));
        let (piece, after) = rest.split_at(cut);
        filter.pass(piece, &mut keep)?;
        rest = after;
    }
    filter.finish(&mut keep)?;
    Ok(kept)
}

fn segment(marker: u8, content: &[u8]) -> Vec<u8> {
    let length = u16::try_from(content.len() + 2).unwrap().to_be_bytes();
    [&[0xFF, marker], &length[..], content].concat()
}

/// Checks a file made of `parts`, those marked `true` being what has to go,
/// whole and in pieces of every small size.
fn check(parts: &[(&[u8], bool)]) {
    let file: Vec<u8> = parts.iter().flat_map(|(part, _)| *part).copied().collect();
    let expected: Vec<u8> = parts
        .iter()
        .filter(|(_, goes)| !goes)
        .flat_map(|(part, _)| *part)
        .copied()
        .collect();
    assert_eq!(without_profiles(&file).as_ref(), Ok(&expected));
    for size in 1..20 {
        assert_eq!(filtered(&file, &[size]).as_ref(), Ok(&expected), "{size}");
    }
    assert_eq!(app2(&expected).0, []);
}

fn refused(parts: &[&[u8]]) {
    let file = parts.concat();
    assert_eq!(without_profiles(&file), Err(Broken));
    for size in 1..9 {
        assert_eq!(filtered(&file, &[size]), Err(Broken), "{size}");
    }
}

const START: &[u8] = &[0xFF, 0xD8];
const END: &[u8] = &[0xFF, 0xD9];

#[test]
fn a_profile_in_several_segments_goes_and_the_rest_stays() {
    let chunk = |number, content: &[u8]| {
        segment(
            0xE2,
            &[&b"ICC_PROFILE\0"[..], &[number, 2], content].concat(),
        )
    };
    let (one, two) = (chunk(1, &[0xFF; 40]), chunk(2, b"\xff\xe2\0\x04ab"));
    let exif = segment(0xE1, b"Exif\0\0\xff\xe2\0\x03x");
    check(&[
        (START, false),
        (&exif, false),
        (&one, true),
        (&two, true),
        (&PHOTO[2..], false),
    ]);
    assert_eq!(without_profiles(PHOTO).as_deref(), Ok(PHOTO));
}

#[test]
fn segments_are_found_where_libjpeg_finds_them() {
    let profile = segment(0xE2, b"abc");
    let filled = [&[0xFF; 300], &profile[..]].concat();
    let frame = segment(0xC2, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
    let scan = segment(0xDA, &[1, 1, 0, 0, 0, 0]);
    let comment = segment(0xFE, b"\xff\xe2");
    check(&[
        (START, false),
        // Junk, a byte FF of data and FFs that fill, before a marker.
        (b"junk\xff\0\xff\xff\0", false),
        (&filled, true),
        (b"\xff\x01\xff\xd3", false),
        (&profile, true),
        (&frame, false),
        (&profile, true),
        (&comment, false),
        (&scan, false),
        // Restart markers, markers that do not exist, and a byte FF.
        (
            b"\x12\xff\0\x34\xff\xd0\x56\xff\xff\xd1\xff\x42\0\x08",
            false,
        ),
        (&profile, true),
        (&scan, false),
        (b"\x9a", false),
        (&filled, true),
        (END, false),
    ]);
}

#[test]
fn a_second_picture_after_the_end_is_left_alone() {
    let scan = segment(0xDA, &[1, 1, 0, 0, 0, 0]);
    let second = segment(0xE2, b"MPF\0");
    let file = [START, &scan, b"\x12", END, START, &second, END].concat();
    assert_eq!(without_profiles(&file).as_ref(), Ok(&file));
    assert_eq!(app2(&file).0, []);
}

#[test]
fn a_length_below_two_is_skipped_as_libjpeg_does() {
    let profile = segment(0xE2, b"abc");
    for length in [0, 1] {
        check(&[
            (START, false),
            (&[0xFF, 0xE2, 0, length], true),
            (&profile, true),
            (&[0xFF, 0xE1, 0, length], false),
            (&profile, true),
        ]);
        for marker in [0xC0, 0xC4, 0xDA, 0xDB, 0xDD] {
            refused(&[START, &[0xFF, marker, 0, length], &profile]);
        }
    }
    check(&[(START, false), (&[0xFF, 0xE2, 0, 2], true), (b"x", false)]);
}

#[test]
fn a_file_that_ends_anywhere_loses_nothing_else() {
    let profile = segment(0xE2, b"abcdef");
    let whole = [START, b"x", &profile, &PHOTO[2..]].concat();
    for end in 0..whole.len() {
        let mut expected = whole[..end.min(3)].to_vec();
        if end == 4 {
            // An FF alone is no marker yet.
            expected.push(0xFF);
        }
        expected.extend(whole[..end].iter().skip(3 + profile.len()));
        assert_eq!(filtered(&whole[..end], &[5]), Ok(expected), "{end}");
    }
}

#[test]
fn what_libjpeg_refuses_is_refused() {
    let profile = segment(0xE2, b"abc");
    // A second start, an end without a picture, and unknown markers.
    for marker in [0xD8, 0xD9, 0x02, 0xBF, 0xC5, 0xC8, 0xCF, 0xDE, 0xF0, 0xFD] {
        refused(&[START, &[0xFF, marker], &profile]);
    }
    let scan = segment(0xDA, &[1, 1, 0, 0, 0, 0]);
    refused(&[START, &scan, b"\x12\xff\xd8", &profile]);
    refused(&[START, &scan, b"\x12\xff\xf3\0\x04", &profile]);
}

#[test]
fn other_files_pass_unchanged() {
    for start in [
        &b"\xff"[..],
        b"\xff\xff\xd8",
        b"\0\xff\xd8",
        b"\x89PNG",
        b"",
    ] {
        let file = [start, &segment(0xE2, b"abc")].concat();
        assert_eq!(filtered(&file, &[1]).as_ref(), Ok(&file));
    }
}

/// Files made of what matters to the reader more often than chance makes them.
fn file() -> impl Strategy<Value = Vec<u8>> {
    let content = || {
        prop::collection::vec(
            prop_oneof![Just(0xFF), Just(0xE2), Just(0), Just(2), any::<u8>()],
            0..12,
        )
    };
    let part = prop_oneof![
        content(),
        content().prop_map(|content| segment(0xE2, &content)),
        (any::<u8>(), content()).prop_map(|(marker, content)| segment(marker, &content)),
        (0xC0..=0xFE_u8, content()).prop_map(|(marker, content)| segment(marker, &content)),
        content().prop_map(|content| [&segment(0xDA, &[1, 1, 0, 0, 0, 0])[..], &content].concat()),
        (1..5_usize).prop_map(|count| vec![0xFF; count]),
        (any::<u8>(), 0..3_u8).prop_map(|(marker, length)| vec![0xFF, marker, 0, length]),
        (0xD0..=0xD7_u8).prop_map(|marker| vec![0xFF, marker]),
    ];
    (
        prop::bool::weighted(0.95),
        prop::collection::vec(part, 0..14),
    )
        .prop_map(|(jpeg, parts)| {
            let start = if jpeg { START } else { &[] };
            [start, &parts.concat()].concat()
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn nothing_libjpeg_takes_for_app2_is_left(
        file in file(),
        cuts in prop::collection::vec(1..9_usize, 1..6),
    ) {
        let (found, followed) = app2(&file);
        let kept = filtered(&file, &cuts);
        prop_assert_eq!(&kept, &without_profiles(&file));
        prop_assert_eq!(kept.is_ok(), followed);
        if let Ok(kept) = kept {
            let expected: Vec<u8> = (0..file.len())
                .filter(|at| !found.iter().any(|segment| segment.contains(at)))
                .map(|at| file[at])
                .collect();
            prop_assert_eq!(&kept, &expected);
            prop_assert_eq!(app2(&kept).0, vec![]);
        }
    }

    /// What was handed on before a file is refused has none either.
    #[test]
    fn nothing_is_handed_on_before_a_refusal(file in file(), cut in 1..9_usize) {
        let mut kept = Vec::new();
        let mut filter = ProfileFilter::default();
        for piece in file.chunks(cut) {
            let passed = filter.pass(piece, |piece| {
                kept.extend_from_slice(piece);
                Ok::<_, Broken>(())
            });
            if passed.is_err() {
                break;
            }
        }
        prop_assert_eq!(app2(&kept).0, vec![]);
    }

    #[test]
    fn a_damaged_photo_never_panics(
        at in 0..PHOTO.len(),
        byte in any::<u8>(),
        cut in 1..200_usize,
    ) {
        let mut file = PHOTO.to_vec();
        file[at] = byte;
        let (found, followed) = app2(&file);
        let kept = filtered(&file, &[cut]);
        prop_assert_eq!(kept.is_ok(), followed);
        if found.is_empty() && followed {
            prop_assert_eq!(kept, Ok(file));
        }
    }
}
