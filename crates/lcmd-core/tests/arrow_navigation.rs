use lcmd_core::{AppState, EntryKey, Location, Msg, update};

#[test]
fn remote_directory_navigation_and_parent_preserve_the_cursor() {
    let remote = |uri: &str| Location::Remote { uri: uri.into() };
    let parent = remote("sftp://example.test/one");
    let child = remote("sftp://example.test/one/two");
    let mut state = AppState::new(parent.clone(), Location::local("/"));
    update(&mut state, Msg::Navigate(child.clone()));
    assert_eq!(state.active_tab().location, child);
    update(&mut state, Msg::GoParent);
    assert_eq!(state.active_tab().location, parent);
    assert_eq!(
        state.active_tab().cursor,
        Some(EntryKey {
            location: child,
            name: "two".into(),
        })
    );
}
