use super::*;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A GTK tree that has every text the repository does not, and a staged tree with
/// every binary and data folder of the table.
fn trees(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("lcmd-xtask-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (gtk, staged) = (root.join("gtk"), root.join("stage"));
    for library in LIBRARIES {
        if let Some(pc) = library.pkg_config {
            write(
                &gtk.join("lib/pkgconfig").join(format!("{pc}.pc")),
                &format!("Name: x\nVersion: {}\n", library.version),
            );
        }
        for text in library.texts {
            if !repository()
                .join(COMMITTED)
                .join(library.name)
                .join(text)
                .is_file()
            {
                write(
                    &gtk.join("share/doc").join(library.name).join(text),
                    "text\n",
                );
            }
        }
        for binary in library.binaries {
            write(&staged.join("bin").join(binary), "MZ");
        }
        for data in library.data {
            write(&staged.join(data).join("file"), "data");
        }
    }
    for name in OWN_BINARIES {
        write(&staged.join("bin").join(name), "MZ");
    }
    (gtk, staged)
}

fn run(gtk: &Path, staged: &Path) -> Result<()> {
    stage(&repository(), gtk, staged, &|name| {
        name.starts_with("vcruntime")
    })
}

#[test]
fn every_staged_library_gets_its_texts() {
    let (gtk, staged) = trees("all");
    write(&staged.join("bin/vcruntime140.dll"), "MZ");
    run(&gtk, &staged).unwrap();
    for library in LIBRARIES {
        for text in library.texts {
            let path = staged.join("licenses").join(library.name).join(text);
            assert!(
                fs::metadata(&path).is_ok_and(|meta| meta.len() > 0),
                "{}",
                path.display()
            );
        }
    }
    let readme = fs::read_to_string(staged.join("licenses/README.txt")).unwrap();
    assert!(readme.contains("\r\ngtk4 4.24.2\r\n"), "{readme}");
    assert!(
        readme.contains(&crate::windows_sources::file_name()),
        "{readme}"
    );
    fs::remove_dir_all(gtk.parent().unwrap()).unwrap();
}

#[test]
fn a_missing_text_or_an_unknown_file_stops_the_build_and_is_named() {
    let (gtk, staged) = trees("missing");
    fs::write(gtk.join("share/doc/pango/COPYING"), "").unwrap();
    write(&staged.join("bin/surprise.dll"), "MZ");
    write(&staged.join("share/extra/file"), "data");
    write(&gtk.join("lib/pkgconfig/cairo.pc"), "Version: 9.9.9\n");
    let error = run(&gtk, &staged).unwrap_err().to_string();
    for part in [
        "pango: no licence text COPYING",
        "surprise.dll belongs to no library",
        "share/extra belongs to no library",
        "cairo: the GTK tree has version 9.9.9",
    ] {
        assert!(error.contains(part), "{part} not in {error}");
    }
    fs::remove_dir_all(gtk.parent().unwrap()).unwrap();
}

/// A new GTK stack needs new texts.
#[test]
fn the_table_is_for_the_gtk_stack_that_is_built() {
    let stack = fs::read_to_string(repository().join("packaging/windows/gtk-stack.psd1")).unwrap();
    assert!(
        stack.contains(&format!("GvsbuildVersion = '{GVSBUILD}'")),
        "update LIBRARIES and {COMMITTED} for the new gvsbuild"
    );
}

#[test]
fn the_crate_notices_are_those_of_the_shipped_librsvg() {
    let notices =
        fs::read_to_string(repository().join(COMMITTED).join("librsvg/crates.txt")).unwrap();
    let version = LIBRARIES
        .iter()
        .find(|library| library.name == "librsvg")
        .map(|library| library.version)
        .unwrap();
    assert!(
        notices.contains(&format!("librsvg {version}")),
        "run `cargo xtask licenses --librsvg` on the source of librsvg {version}"
    );
}
