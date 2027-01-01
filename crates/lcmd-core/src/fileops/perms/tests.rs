use std::sync::Arc;

use proptest::prelude::*;

use super::*;
use crate::policy::DenialCode;
use crate::vfs::{FsKind, FsTraits, ReadOnlyReason};
use crate::{Attrs, Location, MemoryVfs, Vfs, VfsRegistry};

fn entry(name: &str, kind: EntryKind, mode: u32, uid: u32, gid: u32) -> Entry {
    Entry {
        name: name.into(),
        location: Location::local(format!("/x/{name}")),
        kind,
        size: Some(0),
        modified: None,
        created: None,
        attrs: Attrs {
            unix_mode: Some(mode),
            uid: Some(uid),
            gid: Some(gid),
            ..Attrs::default()
        },
        content_type: None,
        extra: crate::Properties::empty(),
    }
}

fn link() -> EntryKind {
    EntryKind::Symlink {
        target: "t".into(),
        broken: false,
        to_dir: false,
    }
}

#[test]
fn reported_permissions_come_from_the_properties_alone() {
    use crate::property::PropertyKey;
    let member = |kind: EntryKind, mode: Option<u32>, uid: Option<u64>, user: Option<&str>| {
        let mut entry = entry("m", kind, 0, 0, 0);
        entry.attrs = Attrs::default();
        entry.extra = [
            mode.map(|mode| (keys::UNIX_MODE, PropertyValue::Mode(mode))),
            uid.map(|uid| (keys::UNIX_UID, PropertyValue::UInt(uid))),
            user.map(|user| (archive_keys::USER, PropertyValue::Text(Arc::from(user)))),
        ]
        .into_iter()
        .flatten()
        .map(|(key, value)| (PropertyKey::from_static(key), value))
        .collect();
        entry
    };
    let file = EntryKind::File;
    let silent = member(file.clone(), None, None, None);
    assert!(ReportedPermissions::of(&[silent]).is_empty());
    assert!(ReportedPermissions::of(&[]).is_empty());
    let one = member(file.clone(), Some(0o104_755), Some(1000), Some("anna"));
    let reported = ReportedPermissions::of(std::slice::from_ref(&one));
    assert_eq!(reported.mode, Some(BitSummary::of(0o104_755)));
    assert_eq!(reported.owner, Common::Same("anna (1000)".to_owned()));
    assert_eq!(reported.group, Common::Unknown);
    // Ids beyond 32 bits, a name alone, several items.
    let big = member(file.clone(), None, Some(u64::MAX), None);
    let reported = ReportedPermissions::of(std::slice::from_ref(&big));
    assert_eq!(reported.owner, Common::Same(u64::MAX.to_string()));
    assert_eq!(reported.mode, None);
    let named = member(file.clone(), Some(0o644), None, Some("anna"));
    let reported = ReportedPermissions::of(&[one.clone(), named]);
    assert_eq!(reported.owner, Common::Mixed);
    let bits = reported.mode.unwrap();
    assert_eq!(bits.get(0o400), Tri::On);
    assert_eq!(bits.get(0o100), Tri::Mixed);
    // One that does not say: no bit is common. A link has no permissions.
    let bits = ReportedPermissions::of(&[one.clone(), big]).mode.unwrap();
    assert_eq!(bits.get(0o400), Tri::Mixed);
    let link = member(link(), Some(0o777), Some(1000), Some("anna"));
    let reported = ReportedPermissions::of(&[one, link.clone()]);
    assert_eq!(reported.mode, Some(BitSummary::of(0o104_755)));
    assert_eq!(reported.owner, Common::Same("anna (1000)".to_owned()));
    assert_eq!(ReportedPermissions::of(&[link]).mode, None);
}

#[test]
fn summary_combines_bits_owners_and_kinds() {
    let entries = [
        entry("a", EntryKind::File, 0o100_755, 1000, 100),
        entry("b", EntryKind::File, 0o100_644, 1000, 10),
        entry("c", EntryKind::Dir, 0o044_751, 1000, 100),
        entry("l", link(), 0o120_777, 1000, 100),
    ];
    let summary = PermissionSummary::of(&entries, PermissionModel::Posix);
    assert_eq!(
        (summary.files, summary.folders, summary.symlinks),
        (2, 1, 1)
    );
    let mode = summary.mode.unwrap();
    // The link's 0777 does not count.
    assert_eq!(mode.get(mode::USER_READ | mode::USER_WRITE), Tri::On);
    assert_eq!(mode.get(mode::USER_EXEC), Tri::Mixed);
    assert_eq!(mode.get(mode::GROUP_READ), Tri::On);
    assert_eq!(mode.get(mode::OTHER_WRITE), Tri::Off);
    assert_eq!(mode.get(mode::SETUID), Tri::Mixed);
    assert_eq!(mode.get(mode::OTHER_READ), Tri::Mixed);
    assert_eq!(summary.owner, Common::Same(1000));
    assert_eq!(summary.group, Common::Mixed);
    assert_eq!(summary.modified, Common::Unknown);
    assert_eq!(summary.attributes, None);

    let one = PermissionSummary::of(&entries[..1], PermissionModel::Posix);
    assert_eq!(one.mode, Some(BitSummary::of(0o755)));
    assert_eq!(one.group, Common::Same(100));
    let none = PermissionSummary::of(&entries, PermissionModel::None);
    assert_eq!(none.mode, None);
    assert!(PermissionSummary::of(&[], PermissionModel::Posix).is_empty());
}

#[test]
fn windows_attributes_combine_with_the_read_only_flag() {
    let mut a = entry("a", EntryKind::File, 0, 0, 0);
    a.attrs.unix_mode = None;
    a.attrs.windows_flags = win::ARCHIVE | win::HIDDEN;
    let mut b = a.clone();
    b.attrs.windows_flags = win::ARCHIVE;
    b.attrs.readonly = true;
    let summary = PermissionSummary::of(&[a, b], PermissionModel::WindowsAttributes);
    let attributes = summary.attributes.unwrap();
    assert_eq!(attributes.get(win::ARCHIVE), Tri::On);
    assert_eq!(attributes.get(win::HIDDEN), Tri::Mixed);
    assert_eq!(attributes.get(win::READONLY), Tri::Mixed);
    assert_eq!(attributes.get(win::SYSTEM), Tri::Off);
    assert_eq!(summary.mode, None);
}

#[test]
fn edited_summary_becomes_a_minimal_change() {
    let entries = [
        entry("a", EntryKind::File, 0o100_755, 1000, 100),
        entry("b", EntryKind::File, 0o100_640, 1000, 10),
    ];
    let original = PermissionSummary::of(&entries, PermissionModel::Posix);
    assert_eq!(original.change_to(&original), PermissionChange::default());

    let mut edited = original.clone();
    let mode = edited.mode.as_mut().unwrap();
    mode.set(mode::USER_EXEC, Tri::On); // was mixed
    mode.set(mode::GROUP_READ, Tri::Off); // was on
    mode.set(mode::OTHER_READ, Tri::Off); // was mixed
    mode.set(mode::USER_READ, Tri::On); // unchanged
    edited.group = Common::Same(100);
    edited.owner = Common::Same(1000); // unchanged
    let time = SystemTime::UNIX_EPOCH + std::time::Duration::new(1_000_000, 0);
    edited.modified = Common::Same(time);
    let change = original.change_to(&edited);
    assert_eq!(
        change.mode,
        BitChange {
            set: mode::USER_EXEC,
            clear: mode::GROUP_READ | mode::OTHER_READ,
        }
    );
    assert_eq!(change.group, Some(100));
    assert_eq!(change.owner, None);
    assert_eq!(change.modified, Some(time));
    assert_eq!(change.accessed, None);
    assert_eq!(
        change.attribute_changes(),
        [
            AttributeChange::Permissions,
            AttributeChange::Ownership,
            AttributeChange::Times
        ]
    );
}

#[test]
fn bit_change_helpers() {
    assert_eq!(BitChange::exactly(0o750, 0o777).apply(0o4644), 0o4750);
    assert_eq!(BitChange::set(0o111).apply(0o644), 0o755);
    assert_eq!(BitChange::clear(0o022).apply(0o777), 0o755);
    assert!(BitChange::NONE.is_empty());
    assert!(PermissionChange::default().is_empty());
}

proptest! {
    #[test]
    fn bit_summary_matches_all_and_any(modes in proptest::collection::vec(0u32..=0o7777, 1..6)) {
        let mut summary = BitSummary::of(modes[0]);
        for mode in &modes[1..] {
            summary.add(*mode);
        }
        let all = modes.iter().fold(u32::MAX, |acc, mode| acc & mode);
        let any = modes.iter().fold(0, |acc, mode| acc | mode);
        prop_assert_eq!(summary.on, all);
        prop_assert_eq!(summary.mixed, any & !all);
        // The change from the summary to an edit reproduces the edited bits on every
        // entry and keeps the others.
        let mut edited = summary;
        edited.set(0o700, Tri::On);
        edited.set(0o007, Tri::Off);
        let change = summary.change_to(&edited, mode::PERMISSION_BITS);
        for mode in &modes {
            let result = change.apply(*mode);
            prop_assert_eq!(result & 0o707, 0o700);
            prop_assert_eq!(result & !0o707, mode & !0o707);
        }
    }
}

#[test]
fn editable_follows_the_file_system() {
    let directory = tempfile::tempdir().unwrap();
    let local = crate::LocalVfs.info(&Location::local(directory.path()));
    let editable_local = editable(&local);
    assert_eq!(editable_local.times, Ok(()));
    if cfg!(unix) && local.traits.permissions == PermissionModel::Posix {
        assert_eq!(editable_local.permissions, Ok(()));
        assert_eq!(editable_local.ownership, Ok(()));
        assert_eq!(editable_local.model, PermissionModel::Posix);
    }
    if cfg!(unix) {
        let denial = editable_local.windows_attributes.unwrap_err();
        assert_eq!(
            denial.code,
            DenialCode::MissingCapability(VfsCaps::SET_ATTRIBUTES)
        );
        assert!(
            denial.reason.ends_with("do not support file attributes"),
            "{}",
            denial.reason
        );
    }

    let registry = VfsRegistry::default();
    let zip = Location::Archive {
        container: Box::new(Location::local("/tmp/x.zip")),
        inner: crate::location::ArchivePath("a.txt".into()),
    };
    let archive = editable(&registry.resolve(&zip).info(&zip));
    assert!(!archive.any());
    let denial = archive.permissions.unwrap_err();
    assert_eq!(denial.code, DenialCode::ReadOnly(ReadOnlyReason::Format));
    assert_eq!(denial.reason, "ZIP archives are read-only");

    let memory = editable(&MemoryVfs::new(Vec::new()).info(&Location::Virtual { id: "m".into() }));
    assert_eq!(memory.model, PermissionModel::None);
    assert_eq!(
        memory.ownership.unwrap_err().reason,
        "Virtual folders are read-only"
    );

    let fat = FsInfo {
        label: "Local file system (vfat)".into(),
        kind: FsKind::LOCAL,
        traits: FsTraits {
            permissions: PermissionModel::None,
            ..FsTraits::posix()
        },
        ..FsInfo::basic(VfsCaps::READ | VfsCaps::WRITE | VfsCaps::SET_TIMES | VfsCaps::LOCAL_PATH)
    };
    let fat = editable(&fat);
    assert_eq!(
        fat.permissions.unwrap_err().reason,
        "FAT file systems do not support permissions"
    );
    assert_eq!(
        fat.ownership.unwrap_err().reason,
        "FAT file systems do not support changing owners"
    );
    assert_eq!(fat.times, Ok(()));

    // Windows attributes are shown and changed only where the model has them.
    let windows = FsInfo {
        traits: FsTraits::windows(),
        ..FsInfo::basic(
            VfsCaps::READ
                | VfsCaps::WRITE
                | VfsCaps::PERMISSIONS
                | VfsCaps::SET_ATTRIBUTES
                | VfsCaps::SET_TIMES
                | VfsCaps::LOCAL_PATH,
        )
    };
    let windows = editable(&windows);
    assert_eq!(windows.model, PermissionModel::WindowsAttributes);
    assert_eq!(windows.windows_attributes, Ok(()));
    assert!(windows.permissions.is_err());
    assert!(windows.ownership.is_err());

    // Without native paths nothing can be applied.
    let remote = editable(&FsInfo::basic(
        VfsCaps::READ | VfsCaps::WRITE | VfsCaps::PERMISSIONS,
    ));
    assert_eq!(
        remote.permissions.unwrap_err().code,
        DenialCode::MissingCapability(VfsCaps::LOCAL_PATH)
    );
}

// --- The job -----------------------------------------------------------------

fn wait(manager: &crate::JobManager, job: ChangeAttributes) -> crate::Outcome {
    let events = manager.subscribe();
    let id = manager.submit(job);
    loop {
        match events
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
        {
            crate::JobEvent::State {
                id: event_id,
                state: crate::JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

fn run(job: ChangeAttributes) -> crate::Outcome {
    wait(&crate::JobManager::new(1), job)
}

#[test]
fn policy_denials_fail_the_job_before_anything_changes() {
    let zip = Location::Archive {
        container: Box::new(Location::local("/tmp/lcmd-perms-test.zip")),
        inner: crate::location::ArchivePath("a.txt".into()),
    };
    let change = PermissionChange {
        mode: BitChange::set(0o100),
        ..PermissionChange::default()
    };
    assert_eq!(
        run(ChangeAttributes::new(vec![zip], change)),
        crate::Outcome::Failed("ZIP archives are read-only".into())
    );

    let registry = Arc::new(VfsRegistry::default());
    let virtual_folder = Location::Virtual {
        id: "search:1".into(),
    };
    registry.register(virtual_folder.clone(), Arc::new(MemoryVfs::new(Vec::new())));
    let manager = crate::JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    assert_eq!(
        wait(
            &manager,
            ChangeAttributes::new(vec![virtual_folder], change)
        ),
        crate::Outcome::Failed("Virtual folders are read-only".into())
    );
}

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use super::super::apply::{Walker, portable};
    use super::*;
    use crate::jobs::{JobError, PauseControl};
    use crate::{CancelToken, Outcome};

    fn mode_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn privileged() -> bool {
        accounts::can_change_owner().is_ok()
    }

    fn mode_change(change: BitChange) -> PermissionChange {
        PermissionChange {
            mode: change,
            ..PermissionChange::default()
        }
    }

    type Backend = fn(&mut Walker<'_>, &Path);

    fn backends() -> Vec<(&'static str, Backend)> {
        let mut backends: Vec<(&'static str, Backend)> = vec![("portable", portable::apply_tree)];
        #[cfg(target_os = "linux")]
        backends.push(("linux", super::super::apply::linux::apply_tree));
        backends
    }

    /// Runs `job` with `backend` directly; the errors and the number of entries
    /// reported done.
    fn apply_with(backend: Backend, job: &ChangeAttributes) -> (Vec<JobError>, usize) {
        let cancel = CancelToken::default();
        let pause = PauseControl::default();
        let mut done = 0;
        let mut progress = |_: &Path| done += 1;
        let mut walker = Walker {
            files: &job.files,
            folders: &job.folders,
            recursion: job.recursion,
            cancel: &cancel,
            pause: &pause,
            progress: &mut progress,
            failures: Vec::new(),
        };
        for target in &job.targets {
            let Location::Local(path) = target else {
                panic!("local targets only");
            };
            backend(&mut walker, path);
        }
        let errors = std::mem::take(&mut walker.failures)
            .into_iter()
            .map(super::super::apply::AttributeFailure::into_job_error)
            .collect();
        drop(walker);
        (errors, done)
    }

    /// root/{file (644), dir (755)/{inner (644), sub (755)/deep (600)}}
    fn tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        fs::write(path.join("file"), b"f").unwrap();
        fs::create_dir_all(path.join("dir/sub")).unwrap();
        fs::write(path.join("dir/inner"), b"i").unwrap();
        fs::write(path.join("dir/sub/deep"), b"d").unwrap();
        chmod(&path.join("file"), 0o644);
        chmod(&path.join("dir"), 0o755);
        chmod(&path.join("dir/inner"), 0o644);
        chmod(&path.join("dir/sub"), 0o755);
        chmod(&path.join("dir/sub/deep"), 0o600);
        root
    }

    fn targets(root: &Path) -> Vec<Location> {
        vec![
            Location::local(root.join("file")),
            Location::local(root.join("dir")),
        ]
    }

    #[test]
    fn mode_bits_apply_to_selected_entries_only_by_default() {
        let root = tree();
        let path = root.path();
        let outcome = run(ChangeAttributes::new(
            targets(path),
            mode_change(BitChange {
                set: 0o4070,
                clear: 0o005,
            }),
        ));
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(mode_of(&path.join("file")), 0o4670);
        assert_eq!(mode_of(&path.join("dir")), 0o4770);
        assert_eq!(mode_of(&path.join("dir/inner")), 0o644);
        assert_eq!(mode_of(&path.join("dir/sub/deep")), 0o600);
    }

    #[test]
    fn recursion_modes_choose_files_or_folders_inside() {
        for (name, backend) in backends() {
            for (recursion, inner, sub) in [
                (Recursion::All, 0o640, 0o750),
                (Recursion::FilesOnly, 0o640, 0o755),
                (Recursion::FoldersOnly, 0o644, 0o750),
            ] {
                let root = tree();
                let path = root.path();
                let job =
                    ChangeAttributes::new(targets(path), mode_change(BitChange::clear(0o007)))
                        .with_recursion(recursion)
                        .with_folder_change(mode_change(BitChange::clear(0o005)));
                let (errors, done) = apply_with(backend, &job);
                let case = format!("{name} {recursion:?}");
                assert_eq!(errors, [], "{case}");
                assert_eq!(done, 5, "{case}");
                assert_eq!(mode_of(&path.join("file")), 0o640, "{case}");
                assert_eq!(mode_of(&path.join("dir")), 0o750, "{case}");
                assert_eq!(mode_of(&path.join("dir/inner")), inner, "{case}");
                assert_eq!(mode_of(&path.join("dir/sub")), sub, "{case}");
                assert_eq!(mode_of(&path.join("dir/sub/deep")), 0o600, "{case}");
            }
        }
    }

    #[test]
    fn exec_only_for_folders_is_chmods_capital_x() {
        let root = tree();
        let path = root.path();
        let job = ChangeAttributes::new(targets(path), mode_change(BitChange::set(0o111)))
            .with_recursion(Recursion::All)
            .exec_only_for_folders();
        assert_eq!(run(job), Outcome::Ok);
        assert_eq!(mode_of(&path.join("file")), 0o644);
        assert_eq!(mode_of(&path.join("dir/inner")), 0o644);
        assert_eq!(mode_of(&path.join("dir")), 0o755);
        chmod(&path.join("dir/sub"), 0o700);
        let job = ChangeAttributes::new(
            vec![Location::local(path.join("dir"))],
            mode_change(BitChange::set(0o011)),
        )
        .with_recursion(Recursion::All)
        .exec_only_for_folders();
        assert_eq!(run(job), Outcome::Ok);
        assert_eq!(mode_of(&path.join("dir/sub")), 0o711);
        assert_eq!(mode_of(&path.join("dir/sub/deep")), 0o600);
    }

    #[test]
    fn symlinks_are_never_followed() {
        for (name, backend) in backends() {
            let root = tree();
            let outside = tempfile::tempdir().unwrap();
            let target_file = outside.path().join("target");
            fs::write(&target_file, b"t").unwrap();
            chmod(&target_file, 0o644);
            chmod(outside.path(), 0o755);
            let path = root.path();
            symlink(&target_file, path.join("dir/to-file")).unwrap();
            symlink(outside.path(), path.join("dir/to-dir")).unwrap();
            symlink(outside.path(), path.join("selected-link")).unwrap();
            let mut job = ChangeAttributes::new(
                vec![
                    Location::local(path.join("dir")),
                    Location::local(path.join("selected-link")),
                ],
                mode_change(BitChange::clear(0o077)),
            )
            .with_recursion(Recursion::All);
            let time = SystemTime::UNIX_EPOCH + Duration::new(1_500_000_000, 0);
            job.files.modified = Some(time);
            let (errors, _) = apply_with(backend, &job);
            assert_eq!(errors, [], "{name}");
            assert_eq!(mode_of(&path.join("dir")), 0o700, "{name}");
            assert_eq!(mode_of(&path.join("dir/inner")), 0o600, "{name}");
            assert_eq!(mode_of(&target_file), 0o644, "{name}");
            assert_eq!(mode_of(outside.path()), 0o755, "{name}");
            // Times change on the links themselves.
            for link in ["dir/to-file", "selected-link"] {
                let link_time = fs::symlink_metadata(path.join(link))
                    .unwrap()
                    .modified()
                    .unwrap();
                assert_eq!(link_time, time, "{name} {link}");
            }
            assert_ne!(
                fs::metadata(&target_file).unwrap().modified().unwrap(),
                time,
                "{name}"
            );
        }
    }

    #[test]
    fn folders_losing_access_are_changed_after_their_contents() {
        for (name, backend) in backends() {
            let root = tree();
            let path = root.path();
            let job = ChangeAttributes::new(
                vec![Location::local(path.join("dir"))],
                mode_change(BitChange::set(0o001)),
            )
            .with_recursion(Recursion::All)
            .with_folder_change(mode_change(BitChange::clear(0o500)));
            let (errors, done) = apply_with(backend, &job);
            // Restore access first so the temporary directory can be removed.
            let dir_mode = mode_of(&path.join("dir"));
            chmod(&path.join("dir"), 0o755);
            let sub_mode = mode_of(&path.join("dir/sub"));
            chmod(&path.join("dir/sub"), 0o755);
            assert_eq!(errors, [], "{name}");
            assert_eq!(done, 4, "{name}");
            assert_eq!((dir_mode, sub_mode), (0o255, 0o255), "{name}");
            assert_eq!(mode_of(&path.join("dir/inner")), 0o645, "{name}");
            assert_eq!(mode_of(&path.join("dir/sub/deep")), 0o601, "{name}");
        }
    }

    #[test]
    fn errors_are_reported_per_entry_and_the_rest_continues() {
        if privileged() {
            return;
        }
        for (name, backend) in backends() {
            let root = tree();
            let path = root.path();
            fs::create_dir(path.join("dir/locked")).unwrap();
            fs::write(path.join("dir/locked/hidden"), b"h").unwrap();
            chmod(&path.join("dir/locked/hidden"), 0o644);
            chmod(&path.join("dir/locked"), 0o000);
            let job = ChangeAttributes::new(
                vec![
                    Location::local(path.join("missing")),
                    Location::local(path.join("dir")),
                ],
                mode_change(BitChange::set(0o002)),
            )
            .with_recursion(Recursion::FilesOnly);
            let (errors, _) = apply_with(backend, &job);
            chmod(&path.join("dir/locked"), 0o755);
            let messages: Vec<(String, String)> = errors
                .iter()
                .map(|error| {
                    let Location::Local(at) = &error.location else {
                        panic!("{error:?}")
                    };
                    (
                        at.strip_prefix(path).unwrap().display().to_string(),
                        error.message.to_string(),
                    )
                })
                .collect();
            assert_eq!(
                messages,
                [
                    (
                        "missing".to_owned(),
                        "Reading the attributes failed: No such file or directory".to_owned()
                    ),
                    (
                        "dir/locked".to_owned(),
                        "You do not have permission to open this folder".to_owned()
                    ),
                ],
                "{name}"
            );
            assert_eq!(mode_of(&path.join("dir")), 0o757, "{name}");
            assert_eq!(mode_of(&path.join("dir/inner")), 0o646, "{name}");
            assert_eq!(mode_of(&path.join("dir/sub/deep")), 0o602, "{name}");
            assert_eq!(mode_of(&path.join("dir/locked/hidden")), 0o644, "{name}");
        }
    }

    #[test]
    fn owner_change_without_privileges_fails_per_entry() {
        if privileged() {
            return;
        }
        let root = tree();
        let path = root.path();
        let mine = fs::metadata(path.join("file")).unwrap().uid();
        let job = ChangeAttributes::new(
            targets(path),
            PermissionChange {
                owner: Some(0),
                ..PermissionChange::default()
            },
        )
        .with_folder_change(PermissionChange {
            owner: Some(mine),
            mode: BitChange::clear(0o055),
            ..PermissionChange::default()
        });
        let Outcome::Partial {
            errors, skipped, ..
        } = run(job)
        else {
            panic!("expected errors");
        };
        assert_eq!(skipped, Vec::<Location>::new());
        assert_eq!(
            errors,
            [JobError {
                location: Location::local(path.join("file")),
                message: "Only an administrator can change the owner".into(),
            }]
        );
        // The folder's owner stays (a no-op) and its mode changes.
        assert_eq!(mode_of(&path.join("dir")), 0o700);
        assert_eq!(fs::metadata(path.join("file")).unwrap().uid(), mine);
    }

    #[test]
    fn group_changes_to_an_own_group() {
        let groups = accounts::assignable_groups().unwrap();
        let root = tree();
        let path = root.path();
        let file = path.join("file");
        symlink(&file, path.join("link")).unwrap();
        let current = fs::metadata(&file).unwrap().gid();
        let Some(other) = groups.groups.iter().find(|group| group.id != current) else {
            // The test user has a single group: nothing to change to.
            return;
        };
        for (name, backend) in backends() {
            let both = vec![Location::local(&file), Location::local(path.join("link"))];
            let job = ChangeAttributes::new(
                both.clone(),
                PermissionChange {
                    group: Some(other.id),
                    ..PermissionChange::default()
                },
            );
            assert_eq!(apply_with(backend, &job).0, [], "{name}");
            assert_eq!(fs::metadata(&file).unwrap().gid(), other.id, "{name}");
            assert_eq!(
                fs::symlink_metadata(path.join("link")).unwrap().gid(),
                other.id,
                "{name}"
            );
            let back = ChangeAttributes::new(
                both,
                PermissionChange {
                    group: Some(current),
                    ..PermissionChange::default()
                },
            );
            assert_eq!(apply_with(backend, &back).0, [], "{name}");
            assert_eq!(fs::metadata(&file).unwrap().gid(), current, "{name}");
        }
    }

    #[test]
    fn times_are_set_and_kept_independently() {
        for (name, backend) in backends() {
            let root = tree();
            let file = root.path().join("file");
            let modified = SystemTime::UNIX_EPOCH + Duration::new(1_234_567_890, 500);
            let accessed = SystemTime::UNIX_EPOCH + Duration::new(1_000_000_000, 0);
            let one = |change: PermissionChange| {
                ChangeAttributes::new(vec![Location::local(&file)], change)
            };
            let job = one(PermissionChange {
                modified: Some(modified),
                ..PermissionChange::default()
            });
            assert_eq!(apply_with(backend, &job).0, [], "{name}");
            let metadata = fs::metadata(&file).unwrap();
            assert_eq!(metadata.modified().unwrap(), modified, "{name}");
            assert_ne!(metadata.accessed().unwrap(), accessed, "{name}");
            let job = one(PermissionChange {
                accessed: Some(accessed),
                ..PermissionChange::default()
            });
            assert_eq!(apply_with(backend, &job).0, [], "{name}");
            let metadata = fs::metadata(&file).unwrap();
            assert_eq!(metadata.modified().unwrap(), modified, "{name}");
            assert_eq!(metadata.accessed().unwrap(), accessed, "{name}");
            // Before the epoch.
            let early = SystemTime::UNIX_EPOCH - Duration::new(10, 250_000_000);
            let job = one(PermissionChange {
                modified: Some(early),
                ..PermissionChange::default()
            });
            assert_eq!(apply_with(backend, &job).0, [], "{name}");
            assert_eq!(
                fs::metadata(&file).unwrap().modified().unwrap(),
                early,
                "{name}"
            );
        }
    }

    #[test]
    fn job_reports_progress_and_rejects_invalid_ids_and_windows_attributes() {
        let root = tree();
        let path = root.path();
        let manager = crate::JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit(
            ChangeAttributes::new(targets(path), mode_change(BitChange::set(0o001)))
                .with_recursion(Recursion::All),
        );
        let mut last = None;
        loop {
            match events.recv_timeout(Duration::from_secs(60)).unwrap() {
                crate::JobEvent::Progress {
                    id: event,
                    progress,
                } if event == id => {
                    last = Some(progress);
                }
                crate::JobEvent::State {
                    id: event,
                    state: crate::JobState::Finished(outcome),
                } if event == id => {
                    assert_eq!(outcome, Outcome::Ok);
                    break;
                }
                _ => {}
            }
        }
        let last = last.unwrap();
        assert_eq!((last.files_done, last.files_total), (5, 5));
        assert_eq!(mode_of(&path.join("dir/sub/deep")), 0o601);

        let invalid = PermissionChange {
            owner: Some(u32::MAX),
            ..PermissionChange::default()
        };
        assert_eq!(
            run(ChangeAttributes::new(targets(path), invalid)),
            Outcome::Failed("The owner or group is not valid".into())
        );
        let attributes = PermissionChange {
            attributes: BitChange::set(win::HIDDEN),
            ..PermissionChange::default()
        };
        let Outcome::Failed(reason) = run(ChangeAttributes::new(targets(path), attributes)) else {
            panic!("Windows attributes on a Unix file system");
        };
        assert!(
            reason.ends_with("do not support file attributes"),
            "{reason}"
        );
    }
}

/// The job through a backend with [`VfsCaps::CHANGE_ATTRIBUTES`].
mod through_backend {
    use std::collections::BTreeMap;
    use std::io::{self, Write};
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::{CancelToken, ReadSeek, VfsError, WriteOpts};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        File,
        Dir,
        Link,
    }

    #[derive(Default)]
    struct State {
        /// Path below `fake://s` to kind and mode.
        nodes: BTreeMap<String, (Kind, u32)>,
        /// What was asked to change, in order.
        changed: Vec<(String, Option<u32>, bool)>,
        refused: Vec<String>,
        /// Bits the server leaves out without saying.
        dropped: u32,
        /// The server goes away after this many changes.
        gone_after: Option<usize>,
    }

    #[derive(Default)]
    struct Fake(Mutex<State>);

    fn path_of(location: &Location) -> String {
        let Location::Remote { uri } = location else {
            panic!("{location}");
        };
        uri.strip_prefix("fake://s").unwrap().to_owned()
    }

    fn at(path: &str) -> Location {
        Location::Remote {
            uri: format!("fake://s{path}"),
        }
    }

    fn lost() -> VfsError {
        VfsError::Io {
            location: "fake://s".into(),
            source: io::Error::new(io::ErrorKind::ConnectionRefused, "gone"),
        }
    }

    impl State {
        fn gone(&self) -> bool {
            self.gone_after
                .is_some_and(|after| self.changed.len() >= after)
        }

        fn entry(&self, path: &str) -> Option<Entry> {
            let (kind, mode) = *self.nodes.get(path)?;
            let name = path.rsplit('/').next().unwrap();
            let kind = match kind {
                Kind::File => EntryKind::File,
                Kind::Dir => EntryKind::Dir,
                Kind::Link => link(),
            };
            let mut entry = super::entry(name, kind, mode, 1, 1);
            entry.location = at(path);
            Some(entry)
        }
    }

    impl Vfs for Fake {
        fn capabilities(&self) -> VfsCaps {
            VfsCaps::READ
                | VfsCaps::WRITE
                | VfsCaps::PERMISSIONS
                | VfsCaps::SET_TIMES
                | VfsCaps::CHANGE_ATTRIBUTES
        }

        fn read_dir(
            &self,
            location: &Location,
            _cancel: &CancelToken,
            sink: &mut dyn FnMut(Vec<Entry>),
        ) -> Result<(), VfsError> {
            let state = self.0.lock().unwrap();
            if state.gone() {
                return Err(lost());
            }
            let prefix = format!("{}/", path_of(location));
            sink(
                state
                    .nodes
                    .keys()
                    .filter(|path| {
                        path.strip_prefix(&prefix)
                            .is_some_and(|rest| !rest.contains('/'))
                    })
                    .filter_map(|path| state.entry(path))
                    .collect(),
            );
            Ok(())
        }

        fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
            let state = self.0.lock().unwrap();
            if state.gone() {
                return Err(lost());
            }
            state
                .entry(&path_of(location))
                .ok_or_else(|| VfsError::NotFound(location.to_string()))
        }

        fn open_read(&self, _: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
            Err(VfsError::Unsupported)
        }

        fn open_write(
            &self,
            _: &Location,
            _: WriteOpts,
        ) -> Result<Box<dyn Write + Send>, VfsError> {
            Err(VfsError::Unsupported)
        }

        fn create_dir(&self, _: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }

        fn remove(&self, _: &Location, _: bool) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }

        fn rename(&self, _: &Location, _: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }

        fn set_entry_attributes(
            &self,
            location: &Location,
            mode: Option<u32>,
            modified: Option<SystemTime>,
        ) -> Result<(), VfsError> {
            let path = path_of(location);
            let mut state = self.0.lock().unwrap();
            if state.gone() {
                return Err(lost());
            }
            state.changed.push((path.clone(), mode, modified.is_some()));
            if state.refused.contains(&path) {
                return Err(VfsError::PermissionDenied(location.to_string()));
            }
            let dropped = state.dropped;
            let node = state.nodes.get_mut(&path).unwrap();
            if node.0 == Kind::Link && (mode.is_some() || modified.is_some()) {
                assert!(mode.is_none(), "a link's mode is never changed");
                return Err(VfsError::Unsupported);
            }
            if let Some(mode) = mode {
                node.1 = mode & !dropped;
            }
            Ok(())
        }
    }

    fn tree() -> Arc<Fake> {
        let fake = Fake::default();
        {
            let nodes = &mut fake.0.lock().unwrap().nodes;
            for (path, kind, mode) in [
                ("/d", Kind::Dir, 0o755),
                ("/d/a", Kind::File, 0o644),
                ("/d/link", Kind::Link, 0o777),
                ("/d/sub", Kind::Dir, 0o755),
                ("/d/sub/b", Kind::File, 0o644),
                ("/outside", Kind::File, 0o644),
            ] {
                nodes.insert(path.into(), (kind, mode));
            }
        }
        Arc::new(fake)
    }

    fn run_on(fake: &Arc<Fake>, job: ChangeAttributes) -> crate::Outcome {
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme("fake", fake.clone());
        let manager = crate::JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
        wait(&manager, job)
    }

    fn mode_change(change: BitChange) -> PermissionChange {
        PermissionChange {
            mode: change,
            ..PermissionChange::default()
        }
    }

    fn modes(fake: &Fake) -> Vec<(String, u32)> {
        let state = fake.0.lock().unwrap();
        state
            .nodes
            .iter()
            .filter(|(_, (kind, _))| *kind != Kind::Link)
            .map(|(path, (_, mode))| (path.clone(), *mode))
            .collect()
    }

    fn errors(outcome: crate::Outcome) -> Vec<(String, String)> {
        match outcome {
            crate::Outcome::Partial { errors, .. } => errors
                .into_iter()
                .map(|error| (path_of(&error.location), error.message.to_string()))
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_folder_changes_with_its_contents_and_links_are_left_alone() {
        let fake = tree();
        let job = ChangeAttributes::new(vec![at("/d")], mode_change(BitChange::clear(0o055)))
            .with_recursion(Recursion::All);
        assert_eq!(run_on(&fake, job), crate::Outcome::Ok);
        assert_eq!(
            modes(&fake),
            [
                ("/d".to_owned(), 0o700),
                ("/d/a".to_owned(), 0o600),
                ("/d/sub".to_owned(), 0o700),
                ("/d/sub/b".to_owned(), 0o600),
                ("/outside".to_owned(), 0o644),
            ]
        );
        // Taking access away: folders after their contents.
        let order: Vec<String> = fake
            .0
            .lock()
            .unwrap()
            .changed
            .iter()
            .map(|(path, ..)| path.clone())
            .collect();
        assert_eq!(order, ["/d/a", "/d/sub/b", "/d/sub", "/d"]);
    }

    #[test]
    fn several_items_without_recursion_keep_the_contents() {
        let fake = tree();
        let job = ChangeAttributes::new(
            vec![at("/d"), at("/d/link"), at("/outside")],
            mode_change(BitChange::set(0o001)),
        );
        assert_eq!(run_on(&fake, job), crate::Outcome::Ok);
        let changed = fake.0.lock().unwrap().changed.clone();
        assert_eq!(
            changed,
            [("/outside".to_owned(), Some(0o645), false)],
            "the folder has the bit, the link is skipped"
        );
    }

    #[test]
    fn refusals_and_dropped_bits_are_reported_per_entry() {
        let fake = tree();
        fake.0.lock().unwrap().refused.push("/d/a".into());
        fake.0.lock().unwrap().dropped = 0o2000;
        let job = ChangeAttributes::new(
            vec![at("/d/a"), at("/d/sub/b")],
            mode_change(BitChange::set(0o2000)),
        );
        let errors = errors(run_on(&fake, job));
        assert_eq!(
            errors,
            [
                (
                    "/d/a".to_owned(),
                    "Only the owner or an administrator can change permissions".to_owned()
                ),
                (
                    "/d/sub/b".to_owned(),
                    "The server did not set all permissions; they are now rw-r--r--".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn a_time_the_server_cannot_set_on_a_link_is_said() {
        let fake = tree();
        let change = PermissionChange {
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(5)),
            ..PermissionChange::default()
        };
        let job = ChangeAttributes::new(vec![at("/d/link")], change);
        assert_eq!(
            errors(run_on(&fake, job)),
            [(
                "/d/link".to_owned(),
                "The server cannot change this modification time".to_owned()
            )]
        );
    }

    #[test]
    fn a_server_that_goes_away_stops_the_job_with_one_error() {
        let fake = tree();
        fake.0.lock().unwrap().gone_after = Some(1);
        let job = ChangeAttributes::new(
            vec![at("/d/a"), at("/d/sub/b"), at("/outside")],
            mode_change(BitChange::set(0o001)),
        );
        let errors = errors(run_on(&fake, job));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(fake.0.lock().unwrap().changed.len(), 1);
    }

    #[test]
    fn owners_cannot_be_changed_and_the_backend_allows_the_rest() {
        let fake = tree();
        let info = fake.info(&at("/outside"));
        let editable = editable(&info);
        assert_eq!(editable.permissions, Ok(()));
        assert_eq!(editable.times, Ok(()));
        assert!(editable.ownership.is_err());
        let change = PermissionChange {
            owner: Some(0),
            ..PermissionChange::default()
        };
        let outcome = run_on(&fake, ChangeAttributes::new(vec![at("/outside")], change));
        assert!(matches!(outcome, crate::Outcome::Failed(_)), "{outcome:?}");
        assert_eq!(fake.0.lock().unwrap().changed.len(), 0);
    }
}
