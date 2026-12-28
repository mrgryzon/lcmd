use notify_debouncer_mini::{DebouncedEvent, DebouncedEventKind};

use super::*;

/// The debouncer hands over a few paths in a list with room for all it holds
/// back; the message to the main loop must not keep that room.
#[test]
fn a_message_of_the_watcher_takes_no_more_room_than_its_paths() {
    let mut events = Vec::with_capacity(100_000);
    for name in ["/a/one", "/a/two"] {
        events.push(DebouncedEvent::new(
            PathBuf::from(name),
            DebouncedEventKind::Any,
        ));
    }
    let paths = changed_paths(events);
    assert_eq!(paths, [PathBuf::from("/a/one"), PathBuf::from("/a/two")]);
    assert!(paths.capacity() < 100, "room for {}", paths.capacity());
}
