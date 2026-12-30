//! The example plugins of `docs/PLUGINS.md` open their archives and places
//! and read their fields, and show their files.

#[allow(dead_code)]
mod support;

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use lcmd_core::location::ArchivePath;
use lcmd_core::plugin_fields::{FieldReader, FieldStore, FieldValue};
use lcmd_core::plugin_viewer::PluginViewers;
use lcmd_core::plugin_viewer::read::{self, Input, Pixels, Shown, Subject};
use lcmd_core::plugins::{
    PluginArchiveOptions, PluginArchives, PluginConnection, PluginFileSystemOptions,
    PluginFileSystems, PluginHost, PluginPlace,
};
use lcmd_core::vfs::archive::rewritable::{Changes, CreateOptions, NewData, NewMember};
use lcmd_core::vfs::plugin::SCHEME;
use lcmd_core::vfs::{VfsRegistry, WriteOpts};
use lcmd_core::{CancelToken, LocalVfs, Location, Vfs as _};
use support::{Fixture, eventually, folder};

const ARCHIVE: &str = "A comment.\n-- hello.txt --\nHello\n-- folder/two lines.txt --\n1\n2\n\
                       -- empty --\n-- -- not a marker\n-- last --\nno newline";

/// Lists, reads and changes [`ARCHIVE`] with the plugin `id` installed in `plugins`.
fn check(plugins: &Fixture, id: &str) {
    let archives = PluginArchives::new(
        Arc::new(PluginHost::new(plugins.options())),
        PluginArchiveOptions::default(),
    );
    assert!(
        archives.host().plugins().iter().all(|p| p.manifest.is_ok()),
        "{:?}",
        archives.host().plugins()
    );
    archives.set_enabled([id.to_owned()]);
    let registry = VfsRegistry::default();
    registry.set_plugin_formats(archives.formats());
    let files = folder();
    std::fs::write(files.path.join("a.txtar"), ARCHIVE).unwrap();
    let at = |inner: &str| Location::Archive {
        container: Box::new(Location::local(files.path.join("a.txtar"))),
        inner: ArchivePath(PathBuf::from(inner)),
    };
    let cancel = CancelToken::default();
    let names = |inner: &str| {
        let location = at(inner);
        let mut names = Vec::new();
        registry
            .resolve(&location)
            .read_dir(&location, &cancel, &mut |chunk| {
                names.extend(chunk.into_iter().map(|entry| entry.name));
            })
            .unwrap();
        names.sort();
        names
    };
    assert_eq!(names(""), ["empty", "folder", "hello.txt", "last"]);
    assert_eq!(names("folder"), ["two lines.txt"]);
    for (inner, content) in [
        ("hello.txt", "Hello\n"),
        ("folder/two lines.txt", "1\n2\n"),
        ("empty", "-- -- not a marker\n"),
        ("last", "no newline"),
    ] {
        let location = at(inner);
        let mut text = String::new();
        registry
            .resolve(&location)
            .open_read(&location)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, content, "{inner}");
    }
    check_writing(&registry, &files);
    archives.host().shutdown();
}

/// Changes the archive `a.txtar` in `files`, and makes a new one.
fn check_writing(registry: &VfsRegistry, files: &support::Folder) {
    let vfs = registry.archives();
    let cancel = CancelToken::default();
    let archive = files.path.join("a.txtar");
    let new = |path: &str, text: &str| {
        let source = files.path.join("source");
        let source = source.with_extension(path.replace('/', "-"));
        std::fs::write(&source, text).unwrap();
        NewMember {
            path: path.into(),
            data: NewData::File {
                source,
                size: text.len() as u64,
            },
            modified: None,
            mode: None,
            replace: true,
        }
    };
    let folder = NewMember {
        data: NewData::Folder,
        ..new("new", "")
    };
    let change =
        |changes: &Changes| vfs.rewrite(&Location::local(&archive), changes, &cancel, &|_| {});
    change(&Changes {
        delete: vec!["empty".into()],
        rename: vec![("folder".into(), "Zażółć".into())],
        add: vec![
            folder.clone(),
            new("new/a", "A\n"),
            new("hello.txt", "Bye\n"),
        ],
    })
    .unwrap();
    // The file without a line break stays the last one.
    let text = "A comment.\n-- Zażółć/two lines.txt --\n1\n2\n-- new/a --\nA\n\
                -- hello.txt --\nBye\n-- last --\nno newline";
    assert_eq!(std::fs::read_to_string(&archive).unwrap(), text);
    for (add, reason) in [
        (folder.clone(), "no empty folders"),
        (new("more", "no line break"), "“more”"),
        (new("bad", "-- x --\n"), "“bad”"),
        (new(" name", ""), "“ name”"),
    ] {
        let changes = Changes {
            add: vec![NewMember {
                path: if matches!(add.data, NewData::Folder) {
                    "other".into()
                } else {
                    add.path.clone()
                },
                ..add
            }],
            ..Changes::default()
        };
        let error = change(&changes).unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        if reason == "no empty folders" {
            // The plugin's sentence alone.
            assert!(error.starts_with("Plugin “"), "{error}");
        }
        assert_eq!(std::fs::read_to_string(&archive).unwrap(), text);
    }

    let (format, _) = vfs.creators().next().unwrap();
    let output = files.path.join("new.txtar");
    vfs.create(
        &format.kind(),
        &output,
        vec![folder, new("new/a", "A\n"), new("b", "")],
        &CreateOptions::default(),
        &cancel,
        &|_| {},
    )
    .unwrap();
    let text = std::fs::read_to_string(&output).unwrap();
    assert_eq!(text, "-- new/a --\nA\n-- b --\n");
}

#[test]
fn the_python_example_opens_its_archives() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let id = "org.example.txtar";
    plugins.write(
        id,
        &[
            (
                "plugin.toml",
                include_str!("../../../plugins/examples/txtar-python/plugin.toml"),
            ),
            (
                "txtar.py",
                include_str!("../../../plugins/examples/txtar-python/txtar.py"),
            ),
            (
                "lcmd_plugin.py",
                include_str!("../../../plugins/python/lcmd_plugin.py"),
            ),
        ],
    );
    check(&plugins, id);
}

/// Copies a program to start. On Unix another process copies it: a file this
/// process has open for writing is inherited by a plugin that a test on another
/// thread starts at that moment, and cannot be started while it is.
fn copy_program(from: &std::path::Path, to: &std::path::Path) {
    #[cfg(unix)]
    assert!(
        std::process::Command::new("cp")
            .args([from, to])
            .status()
            .unwrap()
            .success()
    );
    #[cfg(not(unix))]
    std::fs::copy(from, to).unwrap();
}

#[test]
fn the_rust_example_opens_its_archives() {
    let plugins = Fixture::new();
    let id = "org.example.txtar-rust";
    let folder = plugins.write(
        id,
        &[("plugin.toml", include_str!("../examples/txtar/plugin.toml"))],
    );
    // Cargo builds the examples into `examples/` of the profile's folder, which
    // is above the test program (how far depends on Cargo's layout).
    let name = format!("txtar{}", std::env::consts::EXE_SUFFIX);
    let built = std::env::current_exe()
        .unwrap()
        .ancestors()
        .map(|folder| folder.join("examples").join(&name))
        .find(|path| path.is_file())
        .expect("no built example; build it with cargo build --example txtar");
    copy_program(&built, &folder.join(&name));
    check(&plugins, id);
}

#[test]
fn the_python_example_of_fields_counts_text_files() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let id = "org.example.text";
    plugins.write(
        id,
        &[
            (
                "plugin.toml",
                include_str!("../../../plugins/examples/text-python/plugin.toml"),
            ),
            (
                "text.py",
                include_str!("../../../plugins/examples/text-python/text.py"),
            ),
            (
                "lcmd_plugin.py",
                include_str!("../../../plugins/python/lcmd_plugin.py"),
            ),
        ],
    );
    let host = Arc::new(PluginHost::new(plugins.options()));
    let reader = FieldReader::new(Arc::clone(&host), Arc::new(FieldStore::default()));
    reader.set_enabled(&[id.to_owned()].into());
    let files = folder();
    let keys = ["lines", "words", "characters", "encoding", "crlf"]
        .map(|field| format!("plugin.{id}.stats.{field}"));
    let read = |name: &str, contents: &[u8]| {
        let path = files.path.join(name);
        std::fs::write(&path, contents).unwrap();
        let entry = Arc::new(LocalVfs.stat(&Location::local(path)).unwrap());
        let request = reader.request(&entry, &keys, true).expect("a text file");
        eventually("the answer", || request.is_done());
        assert_eq!(request.error(), None);
        keys.each_ref().map(|key| reader.store().value(&entry, key))
    };
    let number = |value| Some(FieldValue::Number(value));
    let text = |value: &str| Some(FieldValue::Text(value.into()));
    let flag = |value| Some(FieldValue::Bool(value));
    assert_eq!(
        read("a.txt", b"one two\r\nthree"),
        [
            number(2.0),
            number(3.0),
            number(14.0),
            text("ASCII"),
            flag(true)
        ]
    );
    // A word and a CR LF across the parts it is read in.
    let mut long = vec![b'x'; 64 * 1024 - 1];
    long.extend_from_slice(b"\r\ny");
    assert_eq!(read("b.txt", &long)[..2], [number(2.0), number(2.0)]);
    assert_eq!(read("c.md", "zażółć\n".as_bytes())[3], text("UTF-8"));
    assert_eq!(read("d.log", b"\xff\n")[3], text("8-bit"));
    assert_eq!(read("e.csv", b"a\0b"), [None, None, None, None, None]);
    host.shutdown();
}

/// Runs `tests` next to the files of the sample they test.
fn python_unit_tests(module: &str, files: &[(&str, &str)]) {
    if !Fixture::new().python() {
        return;
    }
    let tests = folder();
    let helper = include_str!("../../../plugins/python/lcmd_plugin.py");
    for (name, text) in files.iter().chain([&("lcmd_plugin.py", helper)]) {
        std::fs::write(tests.path.join(name), text).unwrap();
    }
    let output = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
        .args(["-B", "-m", "unittest", "-v", module])
        .current_dir(&tests.path)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    println!("{said}");
}

#[test]
fn the_unit_tests_of_the_folder_example_pass() {
    python_unit_tests(
        "test_folder",
        &[
            (
                "folder.py",
                include_str!("../../../plugins/examples/folder-python/folder.py"),
            ),
            ("test_folder.py", include_str!("python/test_folder.py")),
        ],
    );
}

#[test]
fn the_unit_tests_of_the_notebook_example_pass() {
    python_unit_tests(
        "test_notebook",
        &[
            (
                "notebook.py",
                include_str!("../../../plugins/examples/notebook-python/notebook.py"),
            ),
            ("test_notebook.py", include_str!("python/test_notebook.py")),
        ],
    );
}

#[test]
fn the_python_example_of_notebooks_shows_one_and_gives_its_fields() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let id = "org.example.notebook";
    let viewers = viewers(
        &plugins,
        id,
        &[
            (
                "plugin.toml",
                include_str!("../../../plugins/examples/notebook-python/plugin.toml"),
            ),
            (
                "notebook.py",
                include_str!("../../../plugins/examples/notebook-python/notebook.py"),
            ),
        ],
    );
    let data = br##"{"nbformat": 4, "metadata": {"language_info": {"name": "python"}},
        "cells": [{"cell_type": "markdown", "source": ["# Sales"]},
                  {"cell_type": "code", "source": "1 + 1", "outputs": []}]}"##;
    let provider = viewers.matching("a.ipynb", data, &[]).remove(0);
    let shown = read::show(
        &viewers,
        &provider,
        &subject("a.ipynb", data),
        &CancelToken::default(),
    )
    .unwrap();
    let Shown::Markdown(document) = shown else {
        panic!("no Markdown");
    };
    // As lcmd reads it: a heading and a block of code.
    let said = format!("{document:?}");
    assert!(said.contains("Sales") && said.contains("1 + 1"), "{said}");
    assert!(!said.contains("```"), "{said}");

    let host = Arc::new(PluginHost::new(plugins.options()));
    let reader = FieldReader::new(Arc::clone(&host), Arc::new(FieldStore::default()));
    reader.set_enabled(&[id.to_owned()].into());
    let files = folder();
    let path = files.path.join("a.ipynb");
    std::fs::write(&path, data).unwrap();
    let entry = Arc::new(LocalVfs.stat(&Location::local(path)).unwrap());
    let keys = ["language", "cells", "code_cells", "outputs"]
        .map(|field| format!("plugin.{id}.about.{field}"));
    let request = reader.request(&entry, &keys, true).expect("a notebook");
    eventually("the answer", || request.is_done());
    assert_eq!(request.error(), None);
    assert_eq!(
        keys.each_ref().map(|key| reader.store().value(&entry, key)),
        [
            Some(FieldValue::Text("python".into())),
            Some(FieldValue::Number(2.0)),
            Some(FieldValue::Number(1.0)),
            Some(FieldValue::Bool(false)),
        ]
    );
    host.shutdown();
}

#[test]
fn the_python_example_of_a_file_system_shows_and_changes_its_folder() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let id = "org.example.folder";
    plugins.write(
        id,
        &[
            (
                "plugin.toml",
                include_str!("../../../plugins/examples/folder-python/plugin.toml"),
            ),
            (
                "folder.py",
                include_str!("../../../plugins/examples/folder-python/folder.py"),
            ),
            (
                "lcmd_plugin.py",
                include_str!("../../../plugins/python/lcmd_plugin.py"),
            ),
        ],
    );
    let files = folder();
    std::fs::create_dir(files.path.join("sub")).unwrap();
    std::fs::write(files.path.join("sub/a b.txt"), "Hello").unwrap();

    let systems = PluginFileSystems::new(
        Arc::new(PluginHost::new(plugins.options())),
        PluginFileSystemOptions::default(),
    );
    systems.set_enabled([id.to_owned()]);
    let connection = PluginConnection {
        id: "one".into(),
        plugin: id.into(),
        scheme: "folder".into(),
        settings: [("folder".to_owned(), files.path.display().to_string().into())].into(),
        ..PluginConnection::default()
    };
    // A connection from before the box "Read only" stays read only.
    let mut writable = connection.clone();
    writable.id = "two".into();
    writable
        .settings
        .insert("read_only".to_owned(), false.into());
    systems.set_connections([connection, writable]);
    let registry = VfsRegistry::default();
    registry.register_scheme(SCHEME, systems.vfs());
    let root = PluginPlace::root(id, "folder", Some("one"));
    let sub = Location::Remote {
        uri: root.child("sub").to_uri(),
    };
    let mut names = Vec::new();
    registry
        .resolve(&sub)
        .read_dir(&sub, &CancelToken::default(), &mut |chunk| {
            names.extend(chunk.into_iter().map(|entry| entry.name));
        })
        .unwrap();
    assert_eq!(names, ["a b.txt"]);
    let file = Location::Remote {
        uri: root.child("sub").child("a b.txt").to_uri(),
    };
    assert_eq!(registry.resolve(&file).stat(&file).unwrap().size, Some(5));
    let mut text = String::new();
    registry
        .resolve(&file)
        .open_read(&file)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "Hello");

    let refused = registry
        .resolve(&root_location(&root))
        .create_dir(&root_location(&root.child("new")))
        .unwrap_err();
    assert!(refused.to_string().contains("Read only"), "{refused}");
    assert!(!files.path.join("new").exists());

    let root = PluginPlace::root(id, "folder", Some("two"));
    let new = root_location(&root.child("new"));
    let vfs = registry.resolve(&new);
    vfs.create_dir(&new).unwrap();
    let note = root_location(&root.child("new").child("note.txt"));
    let mut writer = vfs.open_write(&note, WriteOpts).unwrap();
    writer.write_all(b"Changed").unwrap();
    writer.flush().unwrap();
    drop(writer);
    let renamed = root_location(&root.child("sub").child("note.txt"));
    vfs.rename(&note, &renamed).unwrap();
    assert_eq!(
        std::fs::read_to_string(files.path.join("sub/note.txt")).unwrap(),
        "Changed"
    );
    vfs.remove(&renamed, false).unwrap();
    vfs.remove(&new, false).unwrap();
    assert!(!files.path.join("new").exists() && !files.path.join("sub/note.txt").exists());
    systems.host().shutdown();
}

fn root_location(place: &PluginPlace) -> Location {
    Location::Remote {
        uri: place.to_uri(),
    }
}

/// The viewers of the plugin `id`, installed with its `files`.
fn viewers(plugins: &Fixture, id: &str, files: &[(&str, &str)]) -> PluginViewers {
    let mut files = files.to_vec();
    files.push((
        "lcmd_plugin.py",
        include_str!("../../../plugins/python/lcmd_plugin.py"),
    ));
    plugins.write(id, &files);
    let viewers = PluginViewers::new(None);
    viewers.set_enabled(
        Arc::new(PluginHost::new(plugins.options())),
        &[id.to_owned()].into(),
    );
    viewers
}

fn subject(name: &str, data: &[u8]) -> Subject {
    Subject {
        name: name.to_owned(),
        input: Input::Bytes(data.into()),
    }
}

#[test]
fn the_python_example_of_a_picture_decodes_qoi() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let viewers = viewers(
        &plugins,
        "org.example.qoi",
        &[
            (
                "plugin.toml",
                include_str!("../../../plugins/examples/qoi-python/plugin.toml"),
            ),
            (
                "qoi.py",
                include_str!("../../../plugins/examples/qoi-python/qoi.py"),
            ),
        ],
    );
    // A red pixel, a run of one, a green one that is half transparent.
    let data = b"qoif\0\0\0\x03\0\0\0\x01\x04\0\xfe\xff\0\0\xc0\xff\0\xff\0\x80\0\0\0\0\0\0\0\x01";
    let provider = viewers.thumbnail_for_name("a.QOI").unwrap();
    let decode = |data: &[u8]| {
        read::picture(
            &viewers,
            &provider,
            &subject("a.qoi", data),
            None,
            None,
            &CancelToken::default(),
        )
    };
    let picture = decode(data).unwrap();
    assert_eq!((picture.width, picture.height), (3, 1));
    let Pixels::Rgba(pixels) = picture.pixels else {
        panic!("no pixels");
    };
    assert_eq!(
        pixels.pixels,
        [255, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 128]
    );
    for bad in [&data[..15], b"qoif", b"not a picture at all"] {
        assert!(decode(bad).is_err());
    }
}

#[test]
fn the_python_example_of_a_table_lists_sqlite_tables() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let viewers = viewers(
        &plugins,
        "org.example.sqlite",
        &[
            (
                "plugin.toml",
                include_str!("../../../plugins/examples/sqlite-python/plugin.toml"),
            ),
            (
                "tables.py",
                include_str!("../../../plugins/examples/sqlite-python/tables.py"),
            ),
        ],
    );
    let files = folder();
    let path = files.path.join("a.sqlite");
    let made = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
        .args([
            "-c",
            "import sqlite3, sys\n\
             d = sqlite3.connect(sys.argv[1])\n\
             d.execute('create table \"a \"\"b\"\"\" (id, name)')\n\
             d.execute('insert into \"a \"\"b\"\"\" values (1, 2)')\n\
             d.execute('create table c (x)')\n\
             d.commit()",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    // Found by its signature, and read from memory as in an archive.
    let data = std::fs::read(&path).unwrap();
    let provider = viewers.matching("data.bin", &data[..16], &[]).remove(0);
    for input in [
        Input::File {
            path: path.clone(),
            tell_path: true,
        },
        Input::Bytes(data.into()),
    ] {
        let found = read::show(
            &viewers,
            &provider,
            &Subject {
                name: "data.bin".into(),
                input,
            },
            &CancelToken::default(),
        )
        .unwrap();
        let Shown::Table { columns, rows, .. } = found else {
            panic!("no table");
        };
        assert_eq!(columns, ["Table", "Rows", "Columns"]);
        assert_eq!(rows, [["a \"b\"", "1", "id, name"], ["c", "0", "x"]]);
    }
}
