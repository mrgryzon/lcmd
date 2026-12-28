use super::*;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::PathBuf;

fn folder(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("lcmd-xtask-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

/// The sum of `abc`.
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn abc() -> Source {
    Source {
        url: "https://example.org/abc.tar.gz".to_owned(),
        path: "libraries/abc.tar.gz".to_owned(),
        sha256: ABC.to_owned(),
    }
}

#[test]
fn every_library_has_a_sum_and_a_file_name_of_its_own() {
    let mut names = BTreeSet::new();
    for library in LIBRARIES {
        assert!(is_sha256(library.sha256), "{}: no SHA-256", library.name);
        assert!(
            library.source.starts_with("https://"),
            "{}: {}",
            library.name,
            library.source
        );
        let archive = library.archive;
        assert!(
            (archive.ends_with(".tar.xz") || archive.ends_with(".tar.gz"))
                && archive.contains(library.version)
                && !archive.contains('/'),
            "{}: {archive}",
            library.name
        );
        assert!(names.insert(archive), "{archive} twice");
    }
    assert!(is_sha256(GVSBUILD_SHA256));
}

#[test]
fn a_download_is_retried_and_kept_only_with_the_right_sum() {
    let downloads = folder("fetch");
    let calls = Cell::new(0);
    fetch(&downloads, &abc(), &|_, target| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            bail!("no network");
        }
        fs::write(target, "abc")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(calls.get(), 2);
    assert_eq!(fs::read(downloads.join("abc.tar.gz")).unwrap(), b"abc");
    // It is there: nothing to fetch.
    fetch(&downloads, &abc(), &|_, _| bail!("fetched again")).unwrap();
    fs::remove_dir_all(downloads).unwrap();
}

#[test]
fn a_wrong_sum_or_a_failed_download_leaves_nothing() {
    let downloads = folder("wrong");
    for content in [Some("abd"), None] {
        let calls = Cell::new(0);
        let error = fetch(&downloads, &abc(), &|_, target| {
            calls.set(calls.get() + 1);
            // A download that fails leaves what it got.
            fs::write(target, content.unwrap_or("ab"))?;
            if content.is_none() {
                bail!("the connection was closed");
            }
            Ok(())
        })
        .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("https://example.org/abc.tar.gz"), "{error}");
        assert_eq!(calls.get(), ATTEMPTS);
        assert_eq!(fs::read_dir(&downloads).unwrap().count(), 0);
    }
    fs::remove_dir_all(downloads).unwrap();
}

#[test]
fn a_failed_run_leaves_no_archive_not_even_an_old_one() {
    let root = folder("build");
    let output = root.join("dist").join(file_name());
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(&output, "old").unwrap();
    build(&root, &root.join("downloads"), &output, &|_, _| {
        bail!("no network")
    })
    .unwrap_err();
    assert_eq!(fs::read_dir(output.parent().unwrap()).unwrap().count(), 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_crates_are_those_of_the_lock_file_with_their_sums() {
    let lock = format!(
        "version = 4\n\
         [[package]]\nname = \"rsvg\"\nversion = \"1.0.0\"\n\
         [[package]]\nname = \"selectors\"\nversion = \"0.36.1\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         checksum = \"{ABC}\"\n"
    );
    let sources = crate_sources(&lock).unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].path, "librsvg-crates/selectors-0.36.1.crate");
    assert_eq!(
        sources[0].url,
        "https://static.crates.io/crates/selectors/selectors-0.36.1.crate"
    );
    assert_eq!(sources[0].sha256, ABC);
    for bad in [
        lock.replace(ABC, "12"),
        lock.replace(
            "registry+https://github.com/rust-lang/crates.io-index",
            "git+x",
        ),
        lock.replace("\"selectors\"", "\"../selectors\""),
    ] {
        assert!(crate_sources(&bad).is_err(), "{bad}");
    }
}

#[test]
fn the_archive_has_every_file_the_build_script_uses() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = fs::read_to_string(repository.join(SCRIPTS[0])).unwrap();
    let used: Vec<&str> = script
        .split("(Join-Path $PSScriptRoot '")
        .skip(1)
        .filter_map(|rest| rest.split('\'').next())
        .collect();
    assert_ne!(used.len(), 0);
    for name in used {
        assert!(
            SCRIPTS.iter().any(|script| file_part(script) == name),
            "{name} is missing"
        );
    }
}

/// gvsbuild zips the files it is given, and ZIP holds no date before 1980.
#[test]
fn the_files_of_the_archive_have_a_date_that_zip_can_hold() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = folder("dates");
    fs::write(root.join("abc.tar.gz"), "abc").unwrap();
    let output = root.join("sources.tar");
    write_archive(&repository, &root, &[abc()], &output).unwrap();
    let first = fs::read(&output).unwrap();
    let mut archive = tar::Archive::new(first.as_slice());
    let dates: BTreeSet<u64> = archive
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().header().mtime().unwrap())
        .collect();
    // One date for all, after 1980.
    assert_eq!(dates.len(), 1, "{dates:?}");
    assert!(dates.first().is_some_and(|date| *date >= EARLIEST_MTIME));
    // The same source, the same archive.
    write_archive(&repository, &root, &[abc()], &output).unwrap();
    assert!(fs::read(&output).unwrap() == first);
    fs::remove_dir_all(root).unwrap();
}
