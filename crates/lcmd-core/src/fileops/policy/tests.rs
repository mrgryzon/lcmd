use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::vfs::{
    FsTraits, HiddenModel, MemoryVfs, NameRules, PermissionModel, ReadOnlyReason, UnsupportedVfs,
    Vfs,
};
use crate::{Location, Msg, Side, StateChange, Store};

const GIB: u64 = 1 << 30;

const LOCAL_CAPS: VfsCaps = VfsCaps::READ
    .union(VfsCaps::WRITE)
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::RENAME)
    .union(VfsCaps::MOVE)
    .union(VfsCaps::SYMLINK)
    .union(VfsCaps::HARDLINK)
    .union(VfsCaps::TRASH)
    .union(VfsCaps::WATCH)
    .union(VfsCaps::PERMISSIONS)
    .union(VfsCaps::OWNERSHIP)
    .union(VfsCaps::SET_TIMES)
    .union(VfsCaps::SEEK)
    .union(VfsCaps::LOCAL_PATH);

const MUTATING: VfsCaps = VfsCaps::WRITE
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::RENAME)
    .union(VfsCaps::MOVE)
    .union(VfsCaps::SYMLINK)
    .union(VfsCaps::HARDLINK)
    .union(VfsCaps::PERMISSIONS)
    .union(VfsCaps::OWNERSHIP)
    .union(VfsCaps::SET_TIMES)
    .union(VfsCaps::TRASH);

/// What `GioVfs::capabilities` claims.
const GIO_CAPS: VfsCaps = VfsCaps::READ
    .union(VfsCaps::WRITE)
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::RENAME)
    .union(VfsCaps::MOVE)
    .union(VfsCaps::WATCH)
    .union(VfsCaps::SEEK);

fn info(kind: &'static str, label: &'static str, caps: VfsCaps, traits: FsTraits) -> FsInfo {
    FsInfo {
        kind: FsKind::from_static(kind),
        label: Cow::Borrowed(label),
        caps,
        traits,
        properties: crate::property::standard_subset(&[]),
        read_only: None,
    }
}

fn local() -> FsInfo {
    info(
        "local",
        "Local file system (ext4)",
        LOCAL_CAPS,
        FsTraits::posix(),
    )
}

fn local_ro() -> FsInfo {
    FsInfo {
        caps: LOCAL_CAPS - MUTATING,
        read_only: Some(ReadOnlyReason::Mount),
        ..local()
    }
}

fn vfat() -> FsInfo {
    info(
        "local",
        "Local file system (vfat)",
        LOCAL_CAPS
            - (VfsCaps::PERMISSIONS | VfsCaps::OWNERSHIP | VfsCaps::SYMLINK | VfsCaps::HARDLINK),
        FsTraits {
            case: CaseSensitivity::InsensitivePreserving,
            names: NameRules::windows(),
            hidden: HiddenModel::Both,
            permissions: PermissionModel::None,
            mtime_resolution: Duration::from_secs(2),
            max_file_size: Some(u64::from(u32::MAX)),
            ..FsTraits::posix()
        },
    )
}

fn zip() -> FsInfo {
    FsInfo {
        read_only: Some(ReadOnlyReason::Format),
        ..info(
            "archive/zip",
            "ZIP archive",
            VfsCaps::READ,
            FsTraits::posix(),
        )
    }
}

fn uri_traits() -> FsTraits {
    FsTraits {
        path_style: PathStyle::Uri,
        mtime_resolution: Duration::from_secs(1),
        ..FsTraits::posix()
    }
}

fn smb() -> FsInfo {
    info(
        "gvfs/smb",
        "Windows share (SMB)",
        GIO_CAPS,
        FsTraits {
            case: CaseSensitivity::InsensitivePreserving,
            names: NameRules::windows(),
            permissions: PermissionModel::None,
            ..uri_traits()
        },
    )
}

fn sftp() -> FsInfo {
    info("gvfs/sftp", "SFTP", GIO_CAPS, uri_traits())
}

fn http() -> FsInfo {
    FsInfo {
        read_only: Some(ReadOnlyReason::Backend),
        ..info(
            "gvfs/http",
            "Web server (HTTP)",
            GIO_CAPS - MUTATING - VfsCaps::WATCH,
            uri_traits(),
        )
    }
}

fn memory() -> FsInfo {
    MemoryVfs::new(Vec::new()).info(&Location::Virtual { id: "m".into() })
}

fn branch() -> FsInfo {
    FsInfo {
        kind: FsKind::BRANCH,
        label: Cow::Borrowed("Branch view"),
        caps: VfsCaps::READ,
        read_only: Some(ReadOnlyReason::Backend),
        ..local()
    }
}

fn unsupported() -> FsInfo {
    UnsupportedVfs.info(&Location::Remote {
        uri: "foo://host/x".into(),
    })
}

type Expected = Result<(), (DenialCode, &'static str)>;

const OK: Expected = Ok(());

fn no(code: DenialCode, reason: &'static str) -> Expected {
    Err((code, reason))
}

fn read_only(reason: ReadOnlyReason) -> DenialCode {
    DenialCode::ReadOnly(reason)
}

fn missing(caps: VfsCaps) -> DenialCode {
    DenialCode::MissingCapability(caps)
}

#[test]
fn operations_are_checked_against_file_systems() {
    use FsOperation as Op;
    use ReadOnlyReason::{Backend, Format, Mount};
    let (local, local_ro, vfat, zip) = (local(), local_ro(), vfat(), zip());
    let (smb, sftp, http) = (smb(), sftp(), http());
    let (memory, branch, unsupported) = (memory(), branch(), unsupported());
    let unknown = FsInfo::basic(VfsCaps::READ);
    let unsupported_reason = "“foo:” locations are not supported";
    let to = |source: &'static FsInfo, target: &'static FsInfo| {
        OpContext::new().source(source).target(target)
    };
    // `'static` infos keep the table readable.
    let leak = |info: &FsInfo| -> &'static FsInfo { Box::leak(Box::new(info.clone())) };
    let [
        local,
        local_ro,
        vfat,
        zip,
        smb,
        sftp,
        http,
        memory,
        branch,
        unsupported,
        unknown,
    ] = [
        &local,
        &local_ro,
        &vfat,
        &zip,
        &smb,
        &sftp,
        &http,
        &memory,
        &branch,
        &unsupported,
        &unknown,
    ]
    .map(leak);
    let cases: Vec<(Op, OpContext<'static>, Expected)> = vec![
        // Copy and move.
        (Op::Copy, to(local, local), OK),
        (Op::Copy, to(local, vfat), OK),
        (Op::Copy, to(zip, local), OK),
        (Op::Copy, to(local, smb), OK),
        (Op::Copy, to(sftp, local), OK),
        (Op::Copy, to(memory, local), OK),
        (
            Op::Copy,
            to(local, zip),
            no(read_only(Format), "ZIP archives are read-only"),
        ),
        (
            Op::Copy,
            to(local, local_ro),
            no(
                read_only(Mount),
                "This folder is on a read-only mount (ext4)",
            ),
        ),
        (
            Op::Copy,
            to(local, http),
            no(read_only(Backend), "Web servers (HTTP) are read-only"),
        ),
        (
            Op::Copy,
            to(local, memory),
            no(read_only(Backend), "Virtual folders are read-only"),
        ),
        (
            Op::Copy,
            to(local, unknown),
            no(read_only(Backend), "These locations are read-only"),
        ),
        (
            Op::Copy,
            to(local, unsupported),
            no(DenialCode::Unsupported, unsupported_reason),
        ),
        (
            Op::Copy,
            OpContext::new().source(unsupported),
            no(DenialCode::Unsupported, unsupported_reason),
        ),
        (Op::Copy, OpContext::new().source(zip), OK),
        (Op::Move, to(local, smb), OK),
        (Op::Move, to(sftp, local), OK),
        (
            Op::Move,
            to(zip, local),
            no(read_only(Format), "ZIP archives are read-only"),
        ),
        (
            Op::Move,
            to(local_ro, local),
            no(
                read_only(Mount),
                "This folder is on a read-only mount (ext4)",
            ),
        ),
        (
            Op::Move,
            to(local, branch),
            no(read_only(Backend), "Branch views are read-only"),
        ),
        // In place.
        (Op::Rename, OpContext::at(smb), OK),
        (
            Op::Rename,
            OpContext::at(http),
            no(read_only(Backend), "Web servers (HTTP) are read-only"),
        ),
        (Op::Delete, OpContext::at(sftp), OK),
        (
            Op::Delete,
            OpContext::at(memory),
            no(read_only(Backend), "Virtual folders are read-only"),
        ),
        (
            Op::Delete,
            OpContext::at(zip),
            no(read_only(Format), "ZIP archives are read-only"),
        ),
        (Op::Trash, OpContext::at(local), OK),
        (Op::Trash, OpContext::at(vfat), OK),
        (
            Op::Trash,
            OpContext::at(sftp),
            no(
                missing(VfsCaps::TRASH),
                if cfg!(windows) {
                    "SFTP locations have no Recycle Bin"
                } else {
                    "SFTP locations have no trash"
                },
            ),
        ),
        (
            Op::Trash,
            OpContext::at(smb),
            no(
                missing(VfsCaps::TRASH),
                if cfg!(windows) {
                    "Windows shares (SMB) have no Recycle Bin"
                } else {
                    "Windows shares (SMB) have no trash"
                },
            ),
        ),
        (Op::CreateDir, OpContext::at(smb), OK),
        (Op::CreateDir, OpContext::new().target(vfat), OK),
        (
            Op::CreateDir,
            OpContext::at(zip),
            no(read_only(Format), "ZIP archives are read-only"),
        ),
        (
            Op::CreateFile,
            OpContext::at(local_ro),
            no(
                read_only(Mount),
                "This folder is on a read-only mount (ext4)",
            ),
        ),
        (Op::CreateSymlink, OpContext::at(local), OK),
        (
            Op::CreateSymlink,
            OpContext::at(vfat),
            no(
                missing(VfsCaps::SYMLINK),
                "FAT file systems do not support symbolic links",
            ),
        ),
        (
            Op::CreateSymlink,
            OpContext::at(sftp),
            no(
                missing(VfsCaps::SYMLINK),
                "SFTP locations do not support symbolic links",
            ),
        ),
        (Op::CreateHardlink, OpContext::at(local), OK),
        (
            Op::CreateHardlink,
            OpContext::at(vfat),
            no(
                missing(VfsCaps::HARDLINK),
                "FAT file systems do not support hard links",
            ),
        ),
        (
            Op::CreateHardlink,
            to(local, local),
            no(
                DenialCode::CrossFileSystem,
                "Hard links can only be created on the same file system",
            ),
        ),
        (
            Op::SetAttributes(AttributeChange::Permissions),
            OpContext::at(local),
            OK,
        ),
        (
            Op::SetAttributes(AttributeChange::Permissions),
            OpContext::at(vfat),
            no(
                missing(VfsCaps::PERMISSIONS),
                "FAT file systems do not support permissions",
            ),
        ),
        (
            Op::SetAttributes(AttributeChange::Ownership),
            OpContext::at(smb),
            no(
                missing(VfsCaps::OWNERSHIP),
                "Windows shares (SMB) do not support changing owners",
            ),
        ),
        (
            Op::SetAttributes(AttributeChange::Times),
            OpContext::at(zip),
            no(read_only(Format), "ZIP archives are read-only"),
        ),
        // Reading.
        (Op::View, OpContext::at(zip), OK),
        (Op::View, OpContext::at(http), OK),
        (Op::Browse, OpContext::at(memory), OK),
        (Op::Browse, OpContext::at(branch), OK),
        (
            Op::Browse,
            OpContext::at(unsupported),
            no(DenialCode::Unsupported, unsupported_reason),
        ),
        (Op::Compare, to(zip, local_ro), OK),
        (
            Op::Compare,
            to(local, unsupported),
            no(DenialCode::Unsupported, unsupported_reason),
        ),
        // Native paths.
        (Op::OpenTerminal, OpContext::at(local_ro), OK),
        (
            Op::OpenTerminal,
            OpContext::at(sftp),
            no(
                DenialCode::NotLocal,
                "The terminal works only in local folders, not in SFTP locations",
            ),
        ),
        (
            Op::OpenTerminal,
            OpContext::at(zip),
            no(
                DenialCode::NotLocal,
                "The terminal works only in local folders, not in ZIP archives",
            ),
        ),
        (Op::Open, OpContext::at(local), OK),
        (Op::Open, OpContext::at(sftp), OK),
        (
            Op::Open,
            OpContext::at(zip),
            no(
                DenialCode::NotLocal,
                "Opening with an application works only in local folders and network \
                 locations, not in ZIP archives",
            ),
        ),
        (
            Op::Edit,
            OpContext::at(smb),
            no(
                DenialCode::NotLocal,
                "The external editor works only in local folders, not in Windows shares (SMB)",
            ),
        ),
        (Op::Search, OpContext::at(local), OK),
        (Op::Search, OpContext::at(zip), OK),
        (
            Op::Search,
            OpContext::at(http),
            no(
                DenialCode::NotLocal,
                "Search works only in local folders and archives, not in web servers (HTTP)",
            ),
        ),
        (Op::Pack, to(local, vfat), OK),
        (
            Op::Pack,
            to(local, smb),
            no(
                DenialCode::NotLocal,
                "Packing works only in local folders, not in Windows shares (SMB)",
            ),
        ),
        (
            Op::Pack,
            to(zip, local),
            no(
                DenialCode::NotLocal,
                "Packing works only in local folders, not in ZIP archives",
            ),
        ),
        (Op::Unpack, to(local, local), OK),
        (
            Op::Unpack,
            to(local, local_ro),
            no(
                read_only(Mount),
                "This folder is on a read-only mount (ext4)",
            ),
        ),
        (Op::UpdateArchive, OpContext::at(local), OK),
        (
            Op::UpdateArchive,
            OpContext::at(local_ro),
            no(
                read_only(Mount),
                "This folder is on a read-only mount (ext4)",
            ),
        ),
        (Op::TestArchive, OpContext::at(local_ro), OK),
    ];
    for (op, context, expected) in cases {
        let actual = check(op, &context).map_err(|denial| (denial.code, denial.reason));
        let expected = expected.map_err(|(code, reason)| (code, reason.to_owned()));
        assert_eq!(actual, expected, "{op:?} with {context:?}");
    }
}

#[test]
fn moves_within_one_file_system_may_use_move_instead_of_remove() {
    let renaming = info(
        "test/rename-only",
        "Rename store",
        VfsCaps::READ | VfsCaps::MOVE,
        FsTraits::posix(),
    );
    let context = OpContext::new().source(&renaming).target(&renaming);
    assert_eq!(
        check(FsOperation::Move, &context).map_err(|denial| denial.reason),
        Err("Rename stores do not support deleting".to_owned())
    );
    let same = context.same_file_system(true);
    assert_eq!(check(FsOperation::Move, &same), Ok(()));

    let no_dirs = info(
        "test/flat",
        "Flat store",
        VfsCaps::READ | VfsCaps::WRITE,
        FsTraits::posix(),
    );
    let local = local();
    let files = OpContext::new().source(&local).target(&no_dirs);
    assert_eq!(check(FsOperation::Copy, &files), Ok(()));
    let denial = check(FsOperation::Copy, &files.directories(true)).unwrap_err();
    assert_eq!(denial.code, missing(VfsCaps::CREATE_DIR));
    assert_eq!(denial.reason, "Flat stores do not support creating folders");
}

#[test]
fn names_are_checked_against_the_target_rules() {
    let (smb, vfat, local) = (smb(), vfat(), local());
    let denial = check_name("a:b", &smb).unwrap_err();
    assert_eq!(
        denial.code,
        DenialCode::InvalidName(NameProblem::ForbiddenChar(':'))
    );
    assert_eq!(
        denial.reason,
        "“a:b” is not a valid name on Windows shares (SMB): “:” is not allowed"
    );
    assert_eq!(
        check_name("CON", &vfat).unwrap_err().reason,
        "“CON” is not a valid name on FAT file systems: “CON” is a reserved name"
    );
    assert_eq!(
        check_name("notes.", &vfat).unwrap_err().reason,
        "“notes.” is not a valid name on FAT file systems: names cannot end with a dot or \
         a space"
    );
    assert_eq!(
        check_name("tab\there", &vfat).unwrap_err().reason,
        "“tab\there” is not a valid name on FAT file systems: control characters are not \
         allowed"
    );
    assert!(matches!(
        check_name("x".repeat(256), &local).unwrap_err().code,
        DenialCode::InvalidName(NameProblem::TooLong { max: 255, .. })
    ));
    for name in ["a:b", "CON", "notes.", "Readme"] {
        assert_eq!(check_name(name, &local), Ok(()), "{name}");
    }
}

#[test]
fn file_sizes_are_checked_against_the_target_limit() {
    let (vfat, local) = (vfat(), local());
    assert_eq!(check_file_size(4 * GIB - 1, &vfat), Ok(()));
    let denial = check_file_size(4 * GIB, &vfat).unwrap_err();
    assert_eq!(
        denial.code,
        DenialCode::TooLarge {
            size: 4 * GIB,
            max: 4 * GIB - 1
        }
    );
    assert_eq!(
        denial.reason,
        "FAT file systems cannot store files larger than 4 GiB"
    );
    assert_eq!(check_file_size(u64::MAX, &local), Ok(()));
    assert_eq!(
        check_file("big.iso", 5 * GIB, &vfat).unwrap_err().reason,
        "“big.iso” is too large: FAT file systems cannot store files larger than 4 GiB"
    );
    // The name is checked first.
    assert!(matches!(
        check_file("a?b", 5 * GIB, &vfat).unwrap_err().code,
        DenialCode::InvalidName(_)
    ));
    let odd = FsInfo {
        traits: FsTraits {
            max_file_size: Some(1000),
            ..FsTraits::posix()
        },
        ..local
    };
    assert_eq!(
        check_file_size(1001, &odd).unwrap_err().reason,
        "ext4 file systems cannot store files larger than 1000 B"
    );
}

#[test]
fn same_name_follows_case_sensitivity() {
    assert!(same_name("Readme.TXT", "readme.txt", &vfat()));
    assert!(same_name("Readme.TXT", "readme.txt", &smb()));
    assert!(!same_name("Readme.TXT", "readme.txt", &local()));
    assert!(same_name("a", "a", &local()));
}

#[test]
fn labels_are_named_in_sentences() {
    let named = |label: &'static str| {
        let info = info("x", label, VfsCaps::READ, FsTraits::posix());
        (
            plural(&info),
            plural_mid(&info),
            short_name(&info).into_owned(),
        )
    };
    let cases = [
        ("ZIP archive", "ZIP archives", "ZIP archives", "ZIP archive"),
        (
            "Gzip-compressed TAR archive",
            "Gzip-compressed TAR archives",
            "gzip-compressed TAR archives",
            "Gzip-compressed TAR archive",
        ),
        (
            "Windows share (SMB)",
            "Windows shares (SMB)",
            "Windows shares (SMB)",
            "Windows share (SMB)",
        ),
        (
            "WebDAV (secure)",
            "WebDAV (secure) locations",
            "WebDAV (secure) locations",
            "WebDAV (secure)",
        ),
        // A name of a plugin, not known here.
        (
            "IMAP mailbox",
            "IMAP mailboxes",
            "IMAP mailboxes",
            "IMAP mailbox",
        ),
        ("SFTP", "SFTP locations", "SFTP locations", "SFTP"),
        (
            "Local file system (vfat)",
            "FAT file systems",
            "FAT file systems",
            "FAT",
        ),
        (
            "Local file system (iso9660)",
            "ISO 9660 file systems",
            "ISO 9660 file systems",
            "ISO 9660",
        ),
        (
            "Local file system",
            "Local file systems",
            "local file systems",
            "Local file system",
        ),
        (
            "Remote location (FOO)",
            "Remote locations (FOO)",
            "remote locations (FOO)",
            "Remote location (FOO)",
        ),
    ];
    for (label, plural, middle, short) in cases {
        assert_eq!(
            named(label),
            (plural.to_owned(), middle.to_owned(), short.to_owned()),
            "{label}"
        );
    }
}

#[test]
fn the_registry_resolves_infos_for_locations() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("a.txt");
    std::fs::write(&file, b"a").unwrap();
    let registry = VfsRegistry::default();
    let local = Location::local(&file);
    let folder = Location::local(root.path());
    assert_eq!(
        registry.check(
            FsOperation::Copy,
            std::slice::from_ref(&local),
            Some(&folder)
        ),
        Ok(())
    );
    assert_eq!(
        registry.check(
            FsOperation::CreateHardlink,
            std::slice::from_ref(&local),
            Some(&folder)
        ),
        Ok(()),
        "same backend and mount"
    );
    let archive = Location::Archive {
        container: Box::new(Location::local(root.path().join("x.zip"))),
        inner: crate::location::ArchivePath(std::path::PathBuf::new()),
    };
    let denial = registry
        .check(
            FsOperation::Copy,
            std::slice::from_ref(&local),
            Some(&archive),
        )
        .unwrap_err();
    assert_eq!(denial.code, DenialCode::ReadOnly(ReadOnlyReason::Format));
    assert!(
        denial.reason.ends_with("are read-only"),
        "{}",
        denial.reason
    );
    let member = Location::Archive {
        container: Box::new(Location::local(root.path().join("x.zip"))),
        inner: crate::location::ArchivePath("inner.txt".into()),
    };
    assert_eq!(
        registry
            .check(FsOperation::Delete, std::slice::from_ref(&member), None)
            .unwrap_err()
            .code,
        DenialCode::ReadOnly(ReadOnlyReason::Format)
    );
    let unknown = Location::Remote {
        uri: "foo://host/x".into(),
    };
    assert_eq!(
        registry
            .check(
                FsOperation::Copy,
                std::slice::from_ref(&local),
                Some(&unknown)
            )
            .unwrap_err()
            .reason,
        "“foo:” locations are not supported"
    );
    let virtual_folder = Location::Virtual { id: "gone".into() };
    assert_eq!(
        registry
            .check(
                FsOperation::Browse,
                std::slice::from_ref(&virtual_folder),
                None
            )
            .unwrap_err()
            .code,
        DenialCode::Unsupported
    );
}

#[test]
fn listing_info_is_kept_per_location_and_announced() {
    let mut store = Store::default();
    let changes = store.subscribe();
    store.dispatch(Msg::Refresh);
    let info = Arc::new(local());
    let message = |r#gen| Msg::ListingInfo {
        side: Side::Left,
        tab_id: 0,
        r#gen,
        info: info.clone(),
    };
    // A stale generation is ignored.
    store.dispatch(message(7));
    assert!(store.state().active_tab().fs_info.is_none());
    store.dispatch(message(1));
    assert_eq!(store.state().active_tab().fs_info.as_deref(), Some(&*info));
    assert!(changes.try_iter().any(|change| change
        == StateChange::FsInfoChanged {
            side: Side::Left,
            tab_id: 0
        }));
    // A refresh of the same folder keeps it; another folder clears it.
    store.dispatch(Msg::Refresh);
    assert!(store.state().active_tab().fs_info.is_some());
    store.dispatch(Msg::Navigate(Location::local("/elsewhere")));
    assert!(store.state().active_tab().fs_info.is_none());
}

/// A backend with one description per folder, except for entries called `own-…`,
/// which have their own, and a count of the questions.
#[derive(Default)]
struct Counting {
    asked: std::sync::Mutex<Vec<String>>,
    /// Ask about every entry, as before there was `described_by_folder`.
    each: bool,
}

impl Counting {
    fn path(location: &Location) -> &str {
        match location {
            Location::Remote { uri } => uri.trim_start_matches("count://"),
            other => panic!("{other:?}"),
        }
    }
}

impl Vfs for Counting {
    fn capabilities(&self) -> VfsCaps {
        LOCAL_CAPS
    }
    fn info(&self, location: &Location) -> FsInfo {
        let path = Self::path(location);
        self.asked.lock().unwrap().push(path.to_owned());
        let described = path
            .split('/')
            .rfind(|name| name.starts_with("own-") || name.starts_with("dir-"))
            .unwrap_or("root");
        let mut info = info("local", "", LOCAL_CAPS, FsTraits::posix());
        info.label = Cow::Owned(format!("Local file system ({described})"));
        if described.ends_with("read-only") {
            info.read_only = Some(ReadOnlyReason::Mount);
            info.caps -= MUTATING;
        }
        if described.ends_with("unreadable") {
            info.caps -= VfsCaps::READ | VfsCaps::REMOVE;
        }
        info
    }
    fn described_by_folder(&self, location: &Location) -> bool {
        let name = Self::path(location).rsplit('/').next().unwrap();
        !self.each && name.starts_with("file")
    }
    fn read_dir(
        &self,
        _: &Location,
        _: &crate::CancelToken,
        _: &mut dyn FnMut(Vec<crate::Entry>),
    ) -> Result<(), crate::VfsError> {
        Err(crate::VfsError::Unsupported)
    }
    fn stat(&self, _: &Location) -> Result<crate::Entry, crate::VfsError> {
        Err(crate::VfsError::Unsupported)
    }
    fn open_read(
        &self,
        _: &Location,
    ) -> Result<Box<dyn crate::vfs::ReadSeek + Send>, crate::VfsError> {
        Err(crate::VfsError::Unsupported)
    }
    fn open_write(
        &self,
        _: &Location,
        _: crate::vfs::WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, crate::VfsError> {
        Err(crate::VfsError::Unsupported)
    }
    fn create_dir(&self, _: &Location) -> Result<(), crate::VfsError> {
        Err(crate::VfsError::Unsupported)
    }
    fn remove(&self, _: &Location, _: bool) -> Result<(), crate::VfsError> {
        Err(crate::VfsError::Unsupported)
    }
    fn rename(&self, _: &Location, _: &Location) -> Result<(), crate::VfsError> {
        Err(crate::VfsError::Unsupported)
    }
}

/// Many entries of a folder cost one question, those that may be described
/// otherwise (links, mount points) keep theirs, and the answer is the one that
/// asking about every source gives.
#[test]
fn the_registry_asks_once_for_the_plain_entries_of_a_folder() {
    let at = |path: &str| Location::Remote {
        uri: format!("count://{path}"),
    };
    let files = |folder: &str| -> Vec<Location> {
        (0..1000)
            .map(|n| at(&format!("h/{folder}/file{n}")))
            .collect()
    };
    let with = |folders: &[&str], others: &[&str]| -> Vec<Location> {
        folders
            .iter()
            .flat_map(|folder| files(folder))
            .chain(others.iter().map(|path| at(path)))
            .collect()
    };
    let cases = [
        with(&["dir-a"], &[]),
        with(
            &["dir-a", "dir-b"],
            &["h/dir-a/own-mount", "h/dir-b/folder"],
        ),
        with(&["dir-a"], &["h/dir-a/own-unreadable"]),
        with(&["dir-a"], &["h/dir-a/own-read-only"]),
        with(&["dir-a", "dir-unreadable"], &[]),
        with(&["dir-read-only"], &["h/dir-read-only/own-mount"]),
        with(&[], &["h/dir-a/own-unreadable", "h/dir-a/file1"]),
    ];
    let expected = [2, 5, 3, 3, 3, 3, 3];
    let ask = |each: bool, op, sources: &[Location], target: &Location| {
        let vfs = Arc::new(Counting {
            each,
            ..Counting::default()
        });
        let registry = VfsRegistry::default();
        registry.register_scheme("count", vfs.clone());
        let result = registry.check(op, sources, Some(target));
        let asked = vfs.asked.lock().unwrap().len();
        (result, asked)
    };
    let mut refused = 0;
    for (sources, expected) in cases.iter().zip(expected) {
        for target in ["h/dir-a", "h/dir-c"] {
            let target = at(target);
            for op in [
                FsOperation::Copy,
                FsOperation::View,
                FsOperation::Move,
                FsOperation::Delete,
                FsOperation::CreateHardlink,
                FsOperation::Pack,
                FsOperation::SetAttributes(AttributeChange::Times),
            ] {
                let (result, asked) = ask(false, op, sources, &target);
                let (reference, _) = ask(true, op, sources, &target);
                assert_eq!(result, reference, "{op:?} {:?}", sources.last());
                refused += usize::from(result.is_err());
                if matches!(op, FsOperation::Copy | FsOperation::View) {
                    assert_eq!(asked, expected, "{op:?} {:?}", sources.last());
                }
            }
        }
    }
    assert!(refused > 0);
}

/// An entry said to be described by its folder is; links, mount points (also
/// files, as containers have) and what has no folder are not said to be.
#[test]
fn local_entries_described_by_their_folder_have_its_info() {
    let vfs = crate::LocalVfs;
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| Location::Local(root.path().join(name));
    std::fs::write(root.path().join("file"), b"x").unwrap();
    std::fs::create_dir(root.path().join("folder")).unwrap();
    assert!(vfs.described_by_folder(&at("file")));
    assert!(vfs.described_by_folder(&at("folder")));
    assert!(!vfs.described_by_folder(&at("missing")));
    assert!(!vfs.described_by_folder(&at("folder/..")));
    assert!(!vfs.described_by_folder(&Location::local("file")));
    assert!(!vfs.described_by_folder(&Location::local("/")));
    #[cfg(target_os = "linux")]
    {
        std::os::unix::fs::symlink("/proc", root.path().join("link")).unwrap();
        assert!(!vfs.described_by_folder(&at("link")));
        assert!(!vfs.described_by_folder(&Location::local("/proc")));
        let folders = [root.path(), "/".as_ref(), "/dev".as_ref(), "/etc".as_ref()];
        let mut plain = 0;
        for folder in folders {
            let info = vfs.info(&Location::local(folder));
            for entry in std::fs::read_dir(folder).unwrap() {
                let entry = Location::Local(entry.unwrap().path());
                if vfs.described_by_folder(&entry) {
                    plain += 1;
                    assert_eq!(vfs.info(&entry), info, "{entry}");
                }
            }
        }
        assert!(plain > 10);
    }
}
