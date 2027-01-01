//! The watcher of a shown folder's parent, which Windows needs to notice the
//! folder being renamed. It runs on any system.

use crate::tests::patience::PATIENCE;
use std::time::{Duration, Instant};

use lcmd_core::{Msg, Side};

use super::start_parent_watcher;

#[test]
fn renaming_the_folder_is_reported_and_its_neighbours_are_not() {
    let root = std::env::temp_dir().join(format!("lcmd-parent-watch-{}", std::process::id()));
    let folder = root.join("shown");
    std::fs::create_dir_all(&folder).unwrap();
    let (sender, receiver) = crate::window::msg_channel::channel();
    let watcher = start_parent_watcher::<notify::RecommendedWatcher>(
        &folder,
        sender,
        Side::Left,
        1,
        2,
        std::sync::Arc::new(|| {}),
    )
    .expect("a watcher of the parent");
    let report = |wait: Duration| {
        let deadline = Instant::now() + wait;
        loop {
            if let Ok(message) = receiver.messages.try_recv() {
                return Some(message);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    std::fs::write(root.join("neighbour.txt"), "x").unwrap();
    assert!(report(Duration::from_millis(700)).is_none());

    std::fs::rename(&folder, root.join("renamed")).unwrap();
    assert!(matches!(
        report(PATIENCE),
        Some(Msg::WatchChanged {
            side: Side::Left,
            tab_id: 1,
            r#gen: 2,
            rescan: false,
            ..
        })
    ));
    drop(watcher);
    std::fs::remove_dir_all(&root).unwrap();
}
