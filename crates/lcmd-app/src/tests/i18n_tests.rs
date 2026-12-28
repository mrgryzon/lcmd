//! End-to-end test of the translation chain: a catalog compiled for a made-up
//! language "xx" translates a Blueprint template string, a string built in
//! Rust and a plural form, and the language setting selects, or turns off, a
//! translation. Ignored: GTK needs a display, and the language comes from the
//! environment, which a running process cannot change, so the test starts
//! itself (see `i18n::init`) in child processes with the environment it needs.

use std::path::Path;
use std::process::Command;

use gtk::prelude::*;

use crate::i18n::{self, gettext, ngettext, pgettext};

const TEST_NAME: &str = "i18n_tests::translation_chain_reaches_templates_code_and_plurals";
const CHILD_ENV: &str = "LCMD_I18N_TEST_CHILD";

/// A GNU message catalog (`.mo`) with the given entries; keys are
/// `msgid`, `ctx\u{4}msgid` or `msgid\0plural`, values the translations
/// (`\0`-separated for plurals).
fn mo(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut entries = entries.to_vec();
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let count = entries.len();
    let originals_at = 28;
    let translations_at = originals_at + 8 * count;
    let strings_at = translations_at + 8 * count;
    let mut originals = Vec::new();
    let mut translations = Vec::new();
    let mut blob = Vec::new();
    for (key, _) in &entries {
        originals.push((key.len(), strings_at + blob.len()));
        blob.extend_from_slice(key.as_bytes());
        blob.push(0);
    }
    for (_, value) in &entries {
        translations.push((value.len(), strings_at + blob.len()));
        blob.extend_from_slice(value.as_bytes());
        blob.push(0);
    }
    let mut out = Vec::new();
    for word in [
        0x9504_12de_u32,
        0,
        u32::try_from(count).unwrap(),
        u32::try_from(originals_at).unwrap(),
        u32::try_from(translations_at).unwrap(),
        0,
        0,
    ] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for (length, offset) in originals.into_iter().chain(translations) {
        out.extend_from_slice(&u32::try_from(length).unwrap().to_le_bytes());
        out.extend_from_slice(&u32::try_from(offset).unwrap().to_le_bytes());
    }
    out.extend_from_slice(&blob);
    out
}

fn write_catalog(root: &Path) {
    let header = "Content-Type: text/plain; charset=UTF-8\nPlural-Forms: nplurals=3; \
        plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);\n";
    let catalog = mo(&[
        ("", header),
        // A string of a Blueprint template (ui/menus.blp).
        ("Files", "Pliki-xx"),
        // A string built in Rust.
        ("Copy", "Kopiuj-xx"),
        ("verb\u{4}Open", "Otworz-xx"),
        (
            "1 byte\0{n} bytes",
            "1 bajt-xx\0{n} bajty-xx\0{n} bajtow-xx",
        ),
    ]);
    let directory = root.join("xx").join("LC_MESSAGES");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("lcmd.mo"), catalog).unwrap();
}

/// The label of the first submenu of the main menu, from the Blueprint template.
fn template_menu_label() -> String {
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let builder = gtk::Builder::from_resource("/io/github/mrgryzon/lcmd/ui/generated/menus.ui");
    let menu: gio::Menu = builder.object("main_menu").unwrap();
    menu.item_attribute_value(0, "label", None)
        .and_then(|value| value.str().map(str::to_owned))
        .unwrap()
}

/// An installed locale other than `C`, `POSIX` and `C.UTF-8`.
fn real_locale() -> String {
    let output = Command::new("locale").arg("-a").output().unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|name| name.starts_with("en_US") && name.to_lowercase().contains("utf"))
        .map(str::to_owned)
        .expect("this test needs an installed non-C locale such as en_US.UTF-8 (see tools/test-container/Dockerfile)")
}

/// What the child process checks; `mode` is the language it is asked for.
fn check_in_child(mode: &str, locale_dir: &Path) {
    // The configured language and the catalog directory, as the application
    // gets them (the directory normally follows from the executable's place).
    assert_eq!(i18n::init_with(Some(locale_dir), mode), None);
    gtk::init().unwrap();
    libadwaita::init().unwrap();
    let translated = mode != "en";
    let expect = |english: &str, xx: &str| {
        if translated {
            xx.to_owned()
        } else {
            english.to_owned()
        }
    };

    // The catalog's header entry is the lookup of the empty msgid: no empty
    // message may come back as the header, and the "Size units" row, which has
    // no description, must have no subtitle.
    assert_eq!(gettext(""), "", "empty msgid in mode {mode}");
    assert_eq!(pgettext("verb", ""), "", "empty msgid in mode {mode}");
    assert_eq!(
        crate::settings::description_text("general.size_units"),
        "",
        "subtitle of Size units in mode {mode}"
    );

    let label = template_menu_label();
    assert!(
        label == expect("Files", "Pliki-xx"),
        "template label was {label:?} in mode {mode}"
    );
    let button = gtk::Button::with_label(&gettext("Copy"));
    assert_eq!(button.label().unwrap(), expect("Copy", "Kopiuj-xx"), "Rust");
    assert_eq!(pgettext("verb", "Open"), expect("Open", "Otworz-xx"));
    for (count, one, form_two, form_three) in [
        (1, "1 bajt-xx", "", ""),
        (3, "", "3 bajty-xx", ""),
        (5, "", "", "5 bajtow-xx"),
        (22, "", "22 bajty-xx", ""),
        (12, "", "", "12 bajtow-xx"),
    ] {
        let wanted = if translated {
            [one, form_two, form_three]
                .into_iter()
                .find(|text| !text.is_empty())
                .unwrap()
                .to_owned()
        } else if count == 1 {
            "1 byte".to_owned()
        } else {
            format!("{count} bytes")
        };
        assert_eq!(
            ngettext("1 byte", "{n} bytes", count),
            wanted,
            "plural of {count}"
        );
    }
}

#[test]
#[ignore = "needs a display; runs itself in child processes (see the module comment)"]
fn translation_chain_reaches_templates_code_and_plurals() {
    // The chain is selected through POSIX locales (`locale -a`, LC_MESSAGES),
    // which Windows does not have; the language is set by environment there.
    if cfg!(windows) {
        return;
    }
    if let Ok(mode) = std::env::var(CHILD_ENV) {
        let locale = std::env::var("LCMD_LOCALE_DIR").unwrap();
        check_in_child(&mode, Path::new(&locale));
        return;
    }
    let root = std::env::temp_dir().join(format!("lcmd-i18n-chain-{}", std::process::id()));
    write_catalog(&root);
    let exe = std::env::current_exe().unwrap();
    // (language asked for in the configuration, environment of the process)
    // gettext ignores the language in the plain "C" locale, so the children
    // need a real one (the test images define en_US.UTF-8).
    let locale = real_locale();
    let locale = locale.as_str();
    #[allow(clippy::type_complexity)]
    let runs: &[(&str, &[(&str, Option<&str>)])] = &[
        // The language is chosen in the configuration, the system says nothing.
        ("xx", &[("LC_ALL", Some(locale)), ("LANGUAGE", None)]),
        // The system language has a translation, the configuration says English.
        ("en", &[("LC_ALL", Some(locale)), ("LANGUAGE", Some("xx"))]),
        // The configuration follows the system, which asks for the translation.
        (
            "system",
            &[("LC_ALL", Some(locale)), ("LANGUAGE", Some("xx"))],
        ),
    ];
    // The same with a C system locale (containers, minimal installs): the
    // child restarts itself with a real message locale. Skipped where the
    // image has no non-C UTF-8 locale.
    #[allow(clippy::type_complexity)]
    let c_locale_runs: &[(&str, &[(&str, Option<&str>)])] = &[
        (
            "xx",
            &[
                ("LC_ALL", None),
                ("LC_MESSAGES", None),
                ("LANG", Some("C.UTF-8")),
                ("LANGUAGE", None),
            ],
        ),
        (
            "xx",
            &[
                ("LC_ALL", Some("C")),
                ("LC_MESSAGES", None),
                ("LANG", None),
                ("LANGUAGE", None),
            ],
        ),
    ];
    let has_real_locale = Command::new("locale").arg("-a").output().is_ok_and(|out| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|name| name.to_lowercase().contains("utf") && !name.starts_with("C."))
    });
    if !has_real_locale {
        eprintln!("skipping the C-locale runs: no non-C UTF-8 locale installed");
    }
    let c_runs = if has_real_locale { c_locale_runs } else { &[] };
    for (mode, environment) in runs.iter().chain(c_runs) {
        let mut command = Command::new(&exe);
        command
            .args([
                "--ignored",
                "--exact",
                TEST_NAME,
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, mode)
            .env("LCMD_LOCALE_DIR", &root)
            .env_remove("LCMD_LANGUAGE_APPLIED");
        for (name, value) in *environment {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "child for {mode:?} with {environment:?} failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
