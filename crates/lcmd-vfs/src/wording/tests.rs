use std::collections::HashMap;

use super::*;

/// Messages with "trash" that Windows never shows: the desktop portal and the
/// words of the Linux desktop entry.
const NOT_ON_WINDOWS: &[&str] = &[
    "the desktop portal cannot trash symbolic links",
    "the desktop portal cannot trash {kind} files",
    "the desktop portal could not move this item to Trash",
    "the desktop portal returned an invalid Trash response",
    "the desktop portal returned an unsupported Trash result: {result}",
    "the file changed while opening it for Trash",
];

/// The messages of the catalog template, by keyword; contexts keep their
/// messages out of the list (search terms hold the words of every system).
fn catalog() -> Vec<HashMap<&'static str, String>> {
    let template = include_str!("../../../../po/lcmd.pot");
    let mut entries = Vec::new();
    for block in template.split("\n\n") {
        let mut entry: HashMap<&'static str, String> = HashMap::new();
        let mut last = None;
        for line in block.lines() {
            let keyword = ["msgctxt", "msgid_plural", "msgid"]
                .into_iter()
                .find(|keyword| line.starts_with(&format!("{keyword} ")));
            let quoted = match keyword {
                Some(keyword) => {
                    last = Some(keyword);
                    &line[keyword.len() + 1..]
                }
                None if line.starts_with('"') => line,
                None => {
                    last = None;
                    continue;
                }
            };
            if let Some(last) = last {
                let text = &quoted[1..quoted.len() - 1];
                entry
                    .entry(last)
                    .or_default()
                    .push_str(&text.replace("\\\"", "\"").replace("\\\\", "\\"));
            }
        }
        if !entry.contains_key("msgctxt") && entry.contains_key("msgid") {
            entries.push(entry);
        }
    }
    entries
}

fn says_trash(text: &str) -> bool {
    text.to_lowercase().contains("trash")
}

#[test]
fn every_message_about_the_trash_has_the_words_of_windows() {
    let mut without = Vec::new();
    for entry in catalog() {
        let message = entry["msgid"].as_str();
        // The Windows messages themselves, and names such as `trash:///`.
        if !says_trash(message) || NOT_ON_WINDOWS.contains(&message) {
            continue;
        }
        let windows = if entry.contains_key("msgid_plural") {
            windows_forms(message).map(|(one, other)| format!("{one}\n{other}"))
        } else {
            windows_message(message).map(str::to_owned)
        };
        if windows.is_none_or(|windows| says_trash(&windows)) {
            without.push(message.to_owned());
        }
    }
    assert_eq!(without, Vec::<String>::new());
}

#[test]
fn the_tables_name_messages_of_the_catalog() {
    let catalog = catalog();
    let known = |message: &str| catalog.iter().any(|entry| entry["msgid"] == message);
    for (message, windows) in MESSAGES {
        assert!(known(message) && known(windows), "{message}");
    }
    for ((one, _), (windows, _)) in PLURAL_MESSAGES {
        assert!(known(one) && known(windows), "{one}");
    }
}

#[test]
fn an_untranslated_windows_message_keeps_the_translation_of_the_other() {
    let catalog = |msgid: &str| match msgid {
        "Trash" => "Kosz".to_owned(),
        "Empty Recycle Bin" => "Opróżnij Kosz".to_owned(),
        _ => msgid.to_owned(),
    };
    assert_eq!(translated("Trash", "Recycle Bin", catalog), "Kosz");
    assert_eq!(
        translated("Empty trash", "Empty Recycle Bin", catalog),
        "Opróżnij Kosz"
    );
    assert_eq!(
        translated("To the trash", "To the Recycle Bin", catalog),
        "To the Recycle Bin"
    );
}
