use super::*;

#[test]
fn configured_association_passes_selected_file_and_first_matching_rule_wins() {
    let associations = [
        AssociationConfig {
            mask: "*.png".into(),
            command: "mock-image-viewer %f".into(),
            extra: std::collections::BTreeMap::default(),
        },
        AssociationConfig {
            mask: "*".into(),
            command: "mock-directory-opener".into(),
            extra: std::collections::BTreeMap::default(),
        },
    ];
    let selected = Path::new("/fixtures/selected image.png");
    open_configured_association(&associations, selected, |command, path| {
        assert_eq!(command, "mock-image-viewer %f");
        assert_eq!(path, selected);
        Ok(())
    })
    .unwrap()
    .unwrap();
}

#[test]
fn backslashes_are_literal_in_windows_commands_and_escapes_elsewhere() {
    assert_eq!(
        split_command_with(r#""C:\Program Files\Ed\ed.exe" -n C:\tmp\a.txt"#, true),
        [r"C:\Program Files\Ed\ed.exe", "-n", r"C:\tmp\a.txt"]
    );
    assert_eq!(
        split_command_with(r"editor two\ words", false),
        ["editor", "two words"]
    );
}

#[test]
fn typical_association_masks_keep_their_meaning() {
    let rule = |mask: &str, command: &str| AssociationConfig {
        mask: mask.into(),
        command: command.into(),
        extra: std::collections::BTreeMap::default(),
    };
    let associations = [
        rule("*.tar.gz;*.tgz", "archiver"),
        rule("|*.bak", "other"),
        rule("regex:^img_[0-9]+\\.raw$", "raw"),
    ];
    let command_for = |file: &str| {
        let mut found = None;
        open_configured_association(&associations, Path::new(file), |command, _| {
            found = Some(command.to_owned());
            Ok(())
        });
        found
    };
    assert_eq!(command_for("/d/a.tar.gz").as_deref(), Some("archiver"));
    assert_eq!(command_for("/d/a.tgz").as_deref(), Some("archiver"));
    assert_eq!(command_for("/d/a.txt").as_deref(), Some("other"));
    assert_eq!(command_for("/d/a.bak"), None);
    // Excluded by `|*.bak` only through the second rule; the raw rule is
    // unreachable for names the exclusion mask already matches.
    assert_eq!(command_for("/d/img_1.raw").as_deref(), Some("other"));
}

#[test]
fn configured_association_failure_is_not_mistaken_for_no_match() {
    let associations = [AssociationConfig {
        mask: "*.png".into(),
        command: "mock-image-viewer".into(),
        extra: std::collections::BTreeMap::default(),
    }];
    let error = open_configured_association(
        &associations,
        Path::new("/fixtures/selected.png"),
        |_, _| Err(std::io::Error::other("mock association launch failed")),
    )
    .expect("a matched association must stop fallback even when launch fails")
    .unwrap_err();
    assert_eq!(error.to_string(), "mock association launch failed");
    assert!(
        open_configured_association(
            &associations,
            Path::new("/fixtures/other.txt"),
            |_, _| panic!("an unmatched association must not launch"),
        )
        .is_none()
    );
}

#[test]
fn command_parser_keeps_quoted_arguments_and_file_placeholders() {
    assert_eq!(
        split_command("editor --title 'two words' %f"),
        ["editor", "--title", "two words", "%f"]
    );
    assert_eq!(
        split_command("editor --title \"two words\""),
        ["editor", "--title", "two words"]
    );
}

#[test]
fn clipboard_uri_parsing_preserves_external_cut_and_copy_semantics() {
    let (cut_paths, moving) = parse_clipboard_uris(
        "cut\nfile:///home/test/one%20file.txt\r\n",
        "x-special/gnome-copied-files",
    );
    assert!(moving);
    assert_eq!(cut_paths, [PathBuf::from("/home/test/one file.txt")]);

    let (copy_paths, moving) =
        parse_clipboard_uris("file:///home/test/copy.txt\r\n", "text/uri-list");
    assert!(!moving);
    assert_eq!(copy_paths, [PathBuf::from("/home/test/copy.txt")]);
}

#[test]
fn gnome_copied_files_text_matches_what_nautilus_writes() {
    let uris = [
        "file:///home/test/a.txt".to_owned(),
        "file:///home/test/b%20c.txt".to_owned(),
    ];
    assert_eq!(
        gnome_copied_files(&uris, false),
        "copy\nfile:///home/test/a.txt\nfile:///home/test/b%20c.txt"
    );
    assert_eq!(
        gnome_copied_files(&uris[..1], true),
        "cut\nfile:///home/test/a.txt"
    );
    // What lcmd writes it reads back.
    let (paths, moving) = parse_clipboard_uris(
        &gnome_copied_files(&uris, true),
        "x-special/gnome-copied-files",
    );
    assert!(moving);
    assert_eq!(
        paths,
        [
            PathBuf::from("/home/test/a.txt"),
            PathBuf::from("/home/test/b c.txt")
        ]
    );
}

#[test]
fn a_file_name_with_placeholders_is_filled_in_once() {
    use std::ffi::OsStr;
    let file = OsStr::new("/a/{} %f.txt");
    let filled = |argument| super::fill_placeholders(argument, file);
    assert_eq!(filled("%f"), file);
    assert_eq!(filled("{}"), file);
    assert_eq!(filled("--in={}:%f"), "--in=/a/{} %f.txt:/a/{} %f.txt");
    assert_eq!(filled("plain"), "plain");
}

/// Nothing in the trash is offered for splitting: items there are only
/// restored, copied out or deleted. Elsewhere a file is, and a link to one.
#[test]
fn nothing_in_the_trash_is_offered_for_splitting() {
    use lcmd_core::EntryKind;
    let items = |location: Location, kind: EntryKind| {
        let entry = Entry {
            name: "name".into(),
            location,
            kind,
            size: Some(1),
            modified: None,
            created: None,
            attrs: lcmd_core::Attrs::default(),
            content_type: None,
            extra: lcmd_core::Properties::default(),
        };
        let menu = gio::Menu::new();
        append_split_items(&menu, &entry);
        menu.n_items()
    };
    let link = || EntryKind::Symlink {
        target: "elsewhere".into(),
        broken: false,
        to_dir: false,
    };
    let trashed = || Location::Remote {
        uri: "trash:///name".into(),
    };
    assert_eq!(items(trashed(), link()), 0);
    assert_eq!(items(trashed(), EntryKind::File), 0);
    assert_eq!(items(Location::local("/tmp/name"), EntryKind::File), 1);
    assert_eq!(items(Location::local("/tmp/name"), link()), 1);
}
