use super::has_parent_row;
use lcmd_core::Location;
use lcmd_core::location::ArchivePath;

#[test]
fn parent_row_decision_per_location_kind() {
    let zip = Location::local("/work/a.zip");
    let root = Location::Archive {
        container: Box::new(zip.clone()),
        inner: ArchivePath(std::path::PathBuf::new()),
    };
    let nested = Location::Archive {
        container: Box::new(zip),
        inner: ArchivePath("a/b".into()),
    };
    assert!(has_parent_row(true, &Location::local("/work")));
    assert!(!has_parent_row(true, &Location::local("/")));
    assert!(has_parent_row(true, &root));
    assert!(has_parent_row(true, &nested));
    assert!(!has_parent_row(false, &nested));
    let remote = |uri: &str| Location::Remote { uri: uri.into() };
    assert!(has_parent_row(true, &remote("sftp://host/home/u")));
    assert!(!has_parent_row(true, &remote("sftp://host")));
    assert!(!has_parent_row(
        true,
        &Location::Virtual {
            id: "branch-1".into()
        }
    ));
}
