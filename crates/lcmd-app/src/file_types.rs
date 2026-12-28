//! What a file type is called where it is shown. A content type is a MIME type
//! on Linux and the extension (`.jpg`) on Windows.

use gtk::gio;

use crate::i18n::{Fill, gettext};

/// The type of `content_type` in words, such as "PNG image".
pub fn description(content_type: &str) -> String {
    let described = gio::content_type_get_description(content_type);
    unnamed_on_windows(content_type, &described)
        .filter(|_| cfg!(windows))
        .unwrap_or_else(|| described.into())
}

/// A name of Explorer's kind, "XYZ file", for a type Windows has no name for;
/// GIO then says ".xyz filetype".
fn unnamed_on_windows(content_type: &str, described: &str) -> Option<String> {
    let extension = content_type.strip_prefix('.')?;
    (described == format!("{content_type} filetype")).then(|| {
        // Translators: the type of a file that Windows has no name for;
        // {extension} is its extension in capitals, such as "XYZ".
        gettext("{extension} file").fill(&[("extension", &extension.to_uppercase())])
    })
}

/// The type as it stands in "… files": "Make it the default for {type} files".
/// Windows' names are names of one file ("Text Document"), so the extension.
pub fn of_files(content_type: &str) -> String {
    if cfg!(windows) && content_type.starts_with('.') {
        content_type.to_owned()
    } else {
        gio::content_type_get_description(content_type).into()
    }
}

/// The MIME type of `content_type`, where the system knows one.
pub fn mime_type(content_type: &str) -> Option<String> {
    if cfg!(windows) {
        // An extension GIO has no type for comes back as it is.
        gio::content_type_get_mime_type(content_type)
            .map(String::from)
            .filter(|mime| mime.contains('/'))
    } else {
        Some(content_type.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_windows_has_no_name_for_is_named_as_explorer_does() {
        assert_eq!(
            unnamed_on_windows(".txt", ".txt filetype").as_deref(),
            Some("TXT file")
        );
        assert_eq!(unnamed_on_windows(".jpg", "JPG File"), None);
        assert_eq!(
            unnamed_on_windows("text/plain", "plain text document"),
            None
        );
    }
}
