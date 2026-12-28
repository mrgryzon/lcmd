use super::location_title_text;
use lcmd_core::{Location, location::ArchivePath};

#[test]
fn archive_root_is_labelled_with_the_archive_name() {
    let archive = |inner: &str| Location::Archive {
        container: Box::new(Location::local("/data/pack.tgz")),
        inner: ArchivePath(inner.into()),
    };
    assert_eq!(location_title_text(&archive("/")), "pack.tgz");
    assert_eq!(location_title_text(&archive("")), "pack.tgz");
    assert_eq!(location_title_text(&archive("/docs/deep")), "deep");
}
