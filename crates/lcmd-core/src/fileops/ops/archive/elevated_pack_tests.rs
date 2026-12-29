//! Pack in an elevated session, where the sources are copied into a staging
//! folder: the archive is the one a job without that makes.
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use crate::fileops::fault::{Action, Point, arm};
use crate::jobs::{Answer, JobEvent, JobState, Outcome};
use crate::vfs::VfsRegistry;
use crate::{BasicPlatform, JobManager, Location};

use super::super::tests::{RulesVfs, fat_rules};
use super::backslash_tests::{Place, Tree, browsed, tree_of};
use super::elevated::Staging;
use super::tests::{await_job, have, manager};
use super::{Pack, PackFormat, PackOptions};

/// Packs as in an elevated session: the sources are not used directly.
fn pack_staged(
    place: &Place,
    archive: &str,
    sources: &[Location],
    options: PackOptions,
) -> Outcome {
    let registry = Arc::new(VfsRegistry::default());
    // The backend of an exact location only: each source has it.
    for source in sources {
        let Location::Local(path) = source else {
            unreachable!()
        };
        RulesVfs::register(&registry, path, fat_rules(u64::MAX));
        assert_eq!(registry.native_path(source), None);
    }
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let job = Pack::new(sources.to_vec(), place.path(archive), options);
    await_job(&manager, job)
}

fn locations(place: &Place, names: &[&str]) -> Vec<Location> {
    names
        .iter()
        .map(|name| Location::local(place.path("src").join(name)))
        .collect()
}

/// Whether a staging folder still has something called `name`.
fn staged(name: &str) -> bool {
    fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("lcmd-elevated-")
        })
        .flat_map(|entry| walkdir::WalkDir::new(entry.path()))
        .flatten()
        .any(|entry| entry.file_name() == name)
}

const ITEMS: [(&str, &str); 5] = [
    ("one/staged pack/a.txt", "1"),
    ("one/staged pack/deep/b.txt", "2"),
    ("one/same.txt", "3"),
    ("two/below/same.txt", "4"),
    ("two/q\\x.txt", "5"),
];

/// The archive of an elevated session has the names of any other.
#[test]
fn names_are_those_of_a_pack_without_staging() {
    let one: &[&str] = &["one/staged pack"];
    let next_to_each_other: &[&str] = &["one/staged pack", "one/same.txt"];
    let apart: &[&str] = &["one/staged pack", "two/q\\x.txt"];
    // A source in another one, as search results may have.
    let nested: &[&str] = &["one/staged pack/deep/b.txt", "one/staged pack", "two/below"];
    let same_name: &[&str] = &["one/same.txt", "two/below/same.txt"];
    for format in PackFormat::creatable(have("7z")) {
        for names in [one, next_to_each_other, apart, nested, same_name] {
            if format == PackFormat::Zip && names == same_name {
                // A ZIP cannot have both, with or without staging.
                continue;
            }
            let place = Place::new();
            place.sources(&ITEMS);
            let sources = locations(&place, names);
            let options = PackOptions::for_format(format);
            let plain = place.path(&format!("plain{}", format.suffix()));
            let job = Pack::new(sources.clone(), &plain, options.clone());
            assert_eq!(
                await_job(&manager(), job),
                Outcome::Ok,
                "{format:?} {names:?}"
            );
            let archive = format!("staged{}", format.suffix());
            assert_eq!(
                pack_staged(&place, &archive, &sources, options),
                Outcome::Ok,
                "{format:?} {names:?}"
            );
            let found: Tree = browsed(&place.path(&archive));
            assert_eq!(found, browsed(&plain), "{format:?} {names:?}");
            assert_ne!(found, Tree::new());
        }
    }
    assert!(!staged("staged pack"), "left in the staging folder");
}

/// What is left out is named by its own path, whether the plan or 7-Zip's
/// common folder shows it.
#[test]
fn what_is_left_out_is_reported_by_its_own_path() {
    for format in PackFormat::creatable(have("7z")) {
        let place = Place::new();
        place.sources(&[
            ("d/..\\x", "evil"),
            ("d/q\\y", "one"),
            ("..\\p/file", "two"),
        ]);
        let sources = locations(&place, &["d", "..\\p/file"]);
        let archive = format!("a{}", format.suffix());
        let outcome = pack_staged(&place, &archive, &sources, PackOptions::for_format(format));
        let Outcome::Partial { errors, .. } = outcome else {
            panic!("{format:?}: {outcome:?}");
        };
        let found: Vec<_> = errors.into_iter().map(|error| error.location).collect();
        let mut expected = locations(&place, &["d/..\\x"]);
        let mut packed = vec![("d/", ""), ("d/q\\y", "one")];
        if format == PackFormat::SevenZip {
            // It stores the folder above the file, too.
            expected.extend(locations(&place, &["..\\p/file"]));
        } else {
            packed.push(("file", "two"));
        }
        assert_eq!(found, expected, "{format:?}");
        assert_eq!(
            browsed(&place.path(&archive)),
            tree_of(&packed),
            "{format:?}"
        );
    }
}

#[test]
fn volumes_are_put_in_place_and_replace_nothing() {
    if !have("7z") {
        return;
    }
    let place = Place::new();
    let mut state = 1_u32;
    let noise: String = (0..200_000)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            char::from(b'!' + u8::try_from((state >> 16) % 90).unwrap())
        })
        .collect();
    place.sources(&[("one/big", &noise), ("two/small", "2")]);
    let sources = locations(&place, &["one/big", "two/small"]);
    let options = PackOptions {
        volume_size: Some(65_536),
        ..PackOptions::for_format(PackFormat::SevenZip)
    };
    let outcome = pack_staged(&place, "v.7z", &sources, options.clone());
    assert_eq!(outcome, Outcome::Ok);
    assert!(place.path("v.7z.002").exists());
    assert_eq!(
        place.unpacked(&place.path("v.7z.001")),
        tree_of(&[
            ("one/", ""),
            ("one/big", &noise),
            ("two/", ""),
            ("two/small", "2"),
        ])
    );
    // As without staging, volumes that are there are not replaced. Only the
    // second is left in the way: of several, the one named would be whichever
    // the file system lists first.
    let volumes = || -> Vec<_> {
        let mut volumes: Vec<_> = fs::read_dir(place.path(""))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("v.7z."))
            .collect();
        volumes.sort();
        volumes
    };
    for name in volumes() {
        fs::remove_file(place.path(&name)).unwrap();
    }
    fs::write(place.path("v.7z.002"), "mine").unwrap();
    let outcome = pack_staged(&place, "v.7z", &sources, options);
    assert!(
        matches!(&outcome, Outcome::Failed(text) if text.contains("v.7z.002")),
        "{outcome:?}"
    );
    assert_eq!(fs::read(place.path("v.7z.002")).unwrap(), b"mine");
    assert_eq!(volumes(), ["v.7z.002"]);
}

/// A file that appears under a name of the archive while it is copied into
/// place is kept, and no other volume stays.
#[test]
fn a_file_that_appears_late_is_not_replaced() {
    let mut state = 1_u32;
    let noise: String = (0..200_000)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            char::from(b'!' + u8::try_from((state >> 16) % 90).unwrap())
        })
        .collect();
    let mut cases = vec![(PackFormat::Tar, "a.tar", None, "a.tar")];
    if have("7z") {
        cases.push((PackFormat::SevenZip, "a.7z", None, "a.7z"));
        cases.push((PackFormat::SevenZip, "v.7z", Some(65_536), "v.7z.002"));
    }
    for (format, archive, volume_size, taken) in cases {
        let place = Place::new();
        place.sources(&[("one/big", &noise)]);
        let sources = locations(&place, &["one/big"]);
        let options = PackOptions {
            volume_size,
            ..PackOptions::for_format(format)
        };
        let theirs = place.path(taken);
        // At the first write below the target: the check of the names is done.
        let _armed = arm(
            &place.path(""),
            Point::Write,
            1,
            Action::Call(Arc::new(move |_| {
                fs::write(&theirs, "of someone else").unwrap();
            })),
        );
        let outcome = pack_staged(&place, archive, &sources, options);
        assert!(
            matches!(&outcome, Outcome::Failed(text) if text.contains(taken)),
            "{archive}: {outcome:?}"
        );
        assert_eq!(fs::read(place.path(taken)).unwrap(), b"of someone else");
        let mut left: Vec<_> = fs::read_dir(place.path(""))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != "src")
            .collect();
        left.sort();
        assert_eq!(left, [taken], "{archive}");
    }
}

#[test]
fn a_staging_folder_with_closed_folders_is_removed() {
    let staging = Staging::new().unwrap();
    let folder = staging.folder("src/closed").unwrap();
    fs::write(folder.join("file"), "x").unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    let root = folder.ancestors().nth(2).map(Path::to_path_buf).unwrap();
    assert!(root.exists());
    drop(staging);
    assert!(!root.exists());
}

/// Nothing the job shows (progress, questions, the outcome) names the staging
/// folder.
#[test]
fn only_the_users_own_paths_are_shown() {
    let place = Place::new();
    place.sources(&ITEMS);
    let sources = locations(
        &place,
        &["one/staged pack", "one/same.txt", "two/below/same.txt"],
    );
    // Two names a ZIP cannot hold both fail while packing the copies; an
    // archive name that a folder has fails while putting it in place.
    fs::create_dir_all(place.path("taken.tar")).unwrap();
    for (archive, sources) in [
        ("ok.tar", &sources[..2]),
        ("same.zip", &sources[1..]),
        ("taken.tar", &sources[..2]),
    ] {
        let registry = Arc::new(VfsRegistry::default());
        for source in sources {
            let Location::Local(path) = source else {
                unreachable!()
            };
            RulesVfs::register(&registry, path, fat_rules(u64::MAX));
        }
        let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let format = if archive.ends_with("zip") {
            PackFormat::Zip
        } else {
            PackFormat::Tar
        };
        let job = manager.submit(Pack::new(
            sources.to_vec(),
            place.path(archive),
            PackOptions::for_format(format),
        ));
        let mut shown = String::new();
        loop {
            let event = events
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap();
            writeln!(shown, "{event:?}").unwrap();
            match event {
                JobEvent::Question { reply, .. } => {
                    let _ = reply.send(Answer::Skip);
                }
                JobEvent::State {
                    id,
                    state: JobState::Finished(_),
                } if id == job => break,
                _ => {}
            }
        }
        let named: Vec<_> = shown
            .lines()
            .filter(|line| line.contains("lcmd-elevated-"))
            .collect();
        assert!(named.is_empty(), "{archive}: {named:#?}");
    }
}
