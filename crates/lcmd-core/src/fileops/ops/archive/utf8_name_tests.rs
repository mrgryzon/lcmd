//! Names that are not valid UTF-8, legal on Linux: left out of the archives
//! lcmd writes, and named at the end, instead of failing the whole job.
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::time::Duration;

use crate::jobs::Outcome;
use crate::{Location, Move};

use super::backslash_tests::{Place, browsed, run, tree_of};
use super::tests::have;
use super::{AddToArchive, Pack, PackFormat, PackOptions};

fn bad_name() -> &'static OsStr {
    OsStr::from_bytes(b"bad\xff.txt")
}

/// `src` with a good file, one with a bad name, a folder holding both and a
/// folder with a bad name.
fn sources(place: &Place) -> Vec<Location> {
    let src = place.path("src");
    let bad_folder = src.join(OsStr::from_bytes(b"dir\xfe"));
    fs::create_dir_all(src.join("folder")).unwrap();
    fs::create_dir_all(&bad_folder).unwrap();
    for file in [
        src.join("good.txt"),
        src.join(bad_name()),
        src.join("folder/inside.txt"),
        src.join("folder").join(bad_name()),
        bad_folder.join("lost.txt"),
    ] {
        fs::write(file, "text").unwrap();
    }
    [
        src.join("good.txt"),
        src.join(bad_name()),
        src.join("folder"),
        bad_folder,
    ]
    .map(Location::local)
    .to_vec()
}

/// The paths a job left out, each for its name.
fn left_out(outcome: &Outcome) -> Vec<Location> {
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(skipped.is_empty(), "{skipped:?}");
    for error in errors {
        assert!(error.message.contains("UTF-8"), "{}", error.message);
    }
    errors.iter().map(|error| error.location.clone()).collect()
}

fn expected_left_out(place: &Place) -> Vec<Location> {
    let src = place.path("src");
    [
        src.join(bad_name()),
        src.join("folder").join(bad_name()),
        src.join(OsStr::from_bytes(b"dir\xfe")),
    ]
    .map(Location::local)
    .to_vec()
}

const PACKED: [(&str, &str); 3] = [
    ("folder/", ""),
    ("folder/inside.txt", "text"),
    ("good.txt", "text"),
];

#[test]
fn every_format_packs_the_rest_and_names_what_it_left_out() {
    for format in PackFormat::creatable(have("7z")) {
        let place = Place::new();
        let sources = sources(&place);
        let archive = place.path(&format!("packed{}", format.suffix()));
        let options = PackOptions::for_format(format);
        let outcome = run(Pack::new(sources, &archive, options));
        assert_eq!(left_out(&outcome), expected_left_out(&place), "{format:?}");
        assert_eq!(browsed(&archive), tree_of(&PACKED), "{format:?}");
    }
}

#[test]
fn nothing_is_written_when_only_such_names_were_chosen() {
    for format in PackFormat::creatable(have("7z")) {
        let place = Place::new();
        let source = place.path("src").join(bad_name());
        fs::create_dir_all(place.path("src")).unwrap();
        fs::write(&source, "text").unwrap();
        let archive = place.path(&format!("packed{}", format.suffix()));
        let options = PackOptions::for_format(format);
        let outcome = run(Pack::new(vec![Location::local(&source)], &archive, options));
        assert_eq!(left_out(&outcome), [Location::local(&source)]);
        assert!(!archive.exists(), "{format:?}");
    }
}

#[test]
fn adding_to_an_archive_leaves_them_out_too() {
    for format in PackFormat::creatable(false) {
        let place = Place::new();
        let archive = place.path(&format!("old{}", format.suffix()));
        let old = place.path("old.txt");
        fs::write(&old, "old").unwrap();
        let options = PackOptions::for_format(format);
        let outcome = run(Pack::new(vec![Location::local(&old)], &archive, options));
        assert_eq!(outcome, Outcome::Ok);
        let sources = sources(&place);
        let outcome = run(AddToArchive::new(&archive, sources, PathBuf::new()));
        assert_eq!(left_out(&outcome), expected_left_out(&place), "{format:?}");
        let mut expected = PACKED.to_vec();
        expected.push(("old.txt", "old"));
        assert_eq!(browsed(&archive), tree_of(&expected), "{format:?}");
    }
}

#[test]
fn a_move_into_a_disk_image_keeps_the_file_it_cannot_hold() {
    use crate::vfs::archive::fat::{FloppySize, format_floppy};
    let place = Place::new();
    let image = place.path("a.img");
    fs::write(&image, format_floppy(FloppySize::Kb1440, "", 1).unwrap()).unwrap();
    let source = place.path("src").join(bad_name());
    fs::create_dir_all(place.path("src")).unwrap();
    fs::write(&source, "text").unwrap();
    let target = Location::Archive {
        container: Box::new(Location::local(&image)),
        inner: crate::location::ArchivePath(PathBuf::new()),
    };
    let manager = super::tests::manager();
    let events = manager.subscribe();
    let id = manager.submit(Move::new(vec![Location::local(&source)], target));
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            crate::JobEvent::Question { reply, .. } => reply.send(crate::Answer::Skip).unwrap(),
            crate::JobEvent::State {
                id: event,
                state: crate::JobState::Finished(outcome),
            } if event == id => break outcome,
            _ => {}
        }
    };
    assert_ne!(outcome, Outcome::Ok);
    assert_eq!(fs::read_to_string(&source).unwrap(), "text");
}
