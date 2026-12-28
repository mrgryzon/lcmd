//! The `Display` of typed core errors is the translated text.
//!
//! The translator can be registered once per process, so this test binary has
//! its own (a table for a few messages) and no other test depends on it.

use lcmd_formats::archive::fat::FatError;
use lcmd_formats::archive::vdisk::DiskError;
use lcmd_vfs::VfsError;
use lcmd_vfs::i18n::{Translator, set_translator};
use lcmd_vfs::vfs::NameProblem;

fn translate(msgid: &str) -> String {
    match msgid {
        "location not found: {path}" => "nie znaleziono: {path}",
        "operation cancelled" => "operacja anulowana",
        "The name is empty" => "Nazwa jest pusta",
        "“{name}” is a reserved name" => "„{name}” jest zarezerwowana",
        "the NTFS boot sector is missing" => "brakuje sektora startowego NTFS",
        "invalid archive at {location}: {reason}" => "nieprawidłowe archiwum {location}: {reason}",
        other => other,
    }
    .to_owned()
}

fn install() {
    set_translator(Translator {
        gettext: translate,
        pgettext: |_, msgid| translate(msgid),
        ngettext: |one, other, n| translate(if n == 1 { one } else { other }),
        npgettext: |_, one, other, n| translate(if n == 1 { one } else { other }),
    });
}

#[test]
fn error_messages_are_translated() {
    install();
    assert_eq!(
        VfsError::NotFound("/tmp/a".into()).to_string(),
        "nie znaleziono: /tmp/a"
    );
    assert_eq!(VfsError::Cancelled.to_string(), "operacja anulowana");
    assert_eq!(NameProblem::Empty.to_string(), "Nazwa jest pusta");
    assert_eq!(
        NameProblem::Reserved("CON".into()).to_string(),
        "„CON” jest zarezerwowana"
    );
    // A message the catalog does not know stays English.
    assert_eq!(
        VfsError::PermissionDenied("x".into()).to_string(),
        "permission denied: x"
    );
}

#[test]
fn static_reasons_are_translated_when_shown() {
    install();
    let disk = DiskError::Invalid("the NTFS boot sector is missing".into());
    assert_eq!(disk.to_string(), "brakuje sektora startowego NTFS");
    let fat = FatError::Invalid("the NTFS boot sector is missing");
    assert_eq!(fat.to_string(), "brakuje sektora startowego NTFS");
    let archive = VfsError::InvalidArchive {
        location: "a.zip".into(),
        reason: "r".into(),
        diagnosis: None,
    };
    assert_eq!(archive.to_string(), "nieprawidłowe archiwum a.zip: r");
}
