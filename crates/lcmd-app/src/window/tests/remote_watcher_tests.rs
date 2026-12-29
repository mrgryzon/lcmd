use super::*;

/// How long to wait for what must come: long enough for a busy computer.
const EVENT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn entry(name: &str) -> lcmd_core::Entry {
    lcmd_core::Entry {
        name: name.into(),
        location: Location::Remote {
            uri: format!("sftp://example.test/{name}"),
        },
        kind: lcmd_core::EntryKind::File,
        size: None,
        modified: None,
        created: None,
        attrs: lcmd_core::Attrs::default(),
        content_type: None,
        extra: lcmd_core::Properties::default(),
    }
}

#[test]
fn snapshot_delta_targets_inactive_tab_and_rejects_stale_generation() {
    let mut store = Store::new(AppState::default());
    store.dispatch(Msg::Navigate(Location::Remote {
        uri: "sftp://example.test/".into(),
    }));
    let tab = store.state().panel(Side::Left).active_tab();
    let (tab_id, r#gen) = (tab.id, tab.listing.generation);
    let old = entry("old");
    store.dispatch(Msg::ListingChunk {
        side: Side::Left,
        tab_id,
        r#gen,
        entries: vec![old.clone()],
    });
    store.dispatch(Msg::ListingDone {
        side: Side::Left,
        tab_id,
        r#gen,
    });
    store.dispatch(Msg::OpenTab);
    let new = entry("new");
    store.dispatch(Msg::ListingDelta {
        side: Side::Left,
        tab_id,
        r#gen,
        removed: vec![old.key()],
        upserted: vec![new.clone()],
    });
    let tab = store
        .state()
        .panel(Side::Left)
        .tabs
        .iter()
        .find(|t| t.id == tab_id)
        .unwrap();
    assert_eq!(tab.listing.entries.len(), 1);
    assert_eq!(tab.listing.entries[0].key(), new.key());
    store.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    store.dispatch(Msg::Refresh);
    store.dispatch(Msg::ListingDelta {
        side: Side::Left,
        tab_id,
        r#gen,
        removed: Vec::new(),
        upserted: vec![old],
    });
    assert_eq!(
        store
            .state()
            .panel(Side::Left)
            .active_tab()
            .listing
            .entries
            .len(),
        0
    );
}

struct TestDirectory(PathBuf);

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn monitor_debounces_changes_and_cancels_with_its_tab() {
    let directory = TestDirectory(PathBuf::from(format!(
        ".lcmd-monitor-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    std::fs::create_dir(&directory.0).unwrap();
    let (sender, receiver) = crate::window::msg_channel::channel();
    let receiver = receiver.messages;
    let watcher = start_remote_watcher(Location::local(&directory.0), sender, Side::Right, 42, 7);
    let assert_scoped = |message| {
        assert!(matches!(
            message,
            Msg::WatchChanged {
                side: Side::Right,
                tab_id: 42,
                r#gen: 7,
                ..
            }
        ));
    };
    assert_scoped(receiver.recv_timeout(EVENT_WAIT).unwrap());
    std::fs::write(directory.0.join("a"), b"a").unwrap();
    std::fs::write(directory.0.join("b"), b"b").unwrap();
    assert_scoped(receiver.recv_timeout(EVENT_WAIT).unwrap());
    assert!(receiver.recv_timeout(Duration::from_millis(100)).is_err());
    let cancel = watcher.cancel.clone();
    drop(watcher);
    assert!(cancel.is_cancelled());
    std::thread::sleep(Duration::from_millis(100));
    while receiver.try_recv().is_ok() {}
    std::fs::write(directory.0.join("c"), b"c").unwrap();
    assert!(receiver.recv_timeout(Duration::from_millis(300)).is_err());
}

/// Reading the folder's entries (a search walking its subfolders, a
/// thumbnailer, the viewer) is not a change: with notify's default event
/// kinds every open was one, and a big folder was re-listed and re-sorted
/// several times a second while a search ran in it.
#[test]
fn local_watcher_ignores_reading_and_reports_changes() {
    let directory = TestDirectory(PathBuf::from(format!(
        ".lcmd-watcher-read-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    std::fs::create_dir_all(directory.0.join("folder")).unwrap();
    std::fs::write(directory.0.join("file"), b"data").unwrap();
    let (sender, receiver) = crate::window::msg_channel::channel();
    let receiver = receiver.messages;
    let _watcher =
        start_watcher::<notify::RecommendedWatcher>(&directory.0, sender, Side::Left, 1, 1)
            .unwrap();
    for _ in 0..20 {
        let _ = std::fs::read_dir(directory.0.join("folder"))
            .unwrap()
            .count();
        let _ = std::fs::read(directory.0.join("file")).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        receiver.recv_timeout(Duration::from_millis(500)).is_err(),
        "reading entries reported a change"
    );
    std::fs::write(directory.0.join("new"), b"n").unwrap();
    assert!(matches!(
        receiver.recv_timeout(EVENT_WAIT).unwrap(),
        Msg::WatchChanged { paths, .. } if paths.iter().any(|path| path.ends_with("new"))
    ));
}
