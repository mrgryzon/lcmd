//! `GtkSpinner` draws nothing when it is shown a second time with GTK 4.24
//! and libadwaita 1.10, as every spinner that comes and goes is. `AdwSpinner`
//! does not have that fault. The fault cannot be seen with the versions of
//! the test container, so the sources are checked.

use std::fs;
use std::path::Path;

fn uses_of_gtk_spinner(folder: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(folder).expect("a source folder") {
        let path = entry.expect("a source file").path();
        if path.is_dir() {
            uses_of_gtk_spinner(&path, found);
        } else if let Ok(text) = fs::read_to_string(&path)
            && ["gtk::Spinner", "Gtk.Spinner", "GtkSpinner\""]
                .iter()
                .any(|name| text.contains(name))
        {
            found.push(path.display().to_string());
        }
    }
}

#[test]
fn no_spinner_of_gtk_is_used() {
    let mut found = Vec::new();
    for folder in ["src", "ui"] {
        uses_of_gtk_spinner(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join(folder),
            &mut found,
        );
    }
    assert!(found.is_empty(), "use AdwSpinner in {found:?}");
}
