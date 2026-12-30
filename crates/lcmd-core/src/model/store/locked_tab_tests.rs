//! Locked tabs: the navigation rule, closing, the lock kind that returns to
//! its folder, and tabs moving between windows.

use super::*;
use crate::state::TabLock;

fn local(path: &str) -> Location {
    Location::local(path)
}

fn generation(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .rev()
        .find_map(|effect| match effect {
            Effect::LoadListing { r#gen, .. } => Some(*r#gen),
            _ => None,
        })
        .expect("a load")
}

/// Marks the active tab's listing as loaded (as the app would after reading).
fn finish_active(state: &mut AppState, effects: &[Effect]) {
    let (side, tab_id) = (state.active, state.active_tab().id);
    update(
        state,
        Msg::ListingDone {
            side,
            tab_id,
            r#gen: generation(effects),
        },
    );
}

fn go(state: &mut AppState, path: &str) {
    let effects = update(state, Msg::Navigate(local(path)));
    finish_active(state, &effects);
}

fn locations(state: &AppState) -> Vec<Location> {
    state
        .panel(state.active)
        .tabs
        .iter()
        .map(|tab| tab.location.clone())
        .collect()
}

/// A state whose active tab has walked `/x` → `/a` (so Back leads to `/x`),
/// then went Back and Forward once more where the case needs it.
fn walked(kind: TabLock, back_first: bool) -> AppState {
    let mut state = AppState::default();
    go(&mut state, "/x");
    go(&mut state, "/a");
    if back_first {
        let effects = update(&mut state, Msg::HistoryBack);
        finish_active(&mut state, &effects);
    }
    update(&mut state, Msg::ToggleTabLock(kind));
    state
}

/// What a navigation of a fixed-locked tab at `/a` (history back `/x`) does:
/// the message and the folder the new tab ends in.
#[test]
fn a_navigation_of_a_fixed_tab_opens_a_new_tab_next_to_it() {
    let cases: Vec<(&str, Msg, bool, &str)> = vec![
        (
            "enter a subfolder",
            Msg::Navigate(local("/a/sub")),
            false,
            "/a/sub",
        ),
        ("go up", Msg::GoParent, false, "/"),
        (
            "a bookmark or a typed path",
            Msg::Navigate(local("/elsewhere")),
            false,
            "/elsewhere",
        ),
        (
            "a place of the Places popup",
            Msg::Navigate(Location::Remote {
                uri: "sftp://host/".into(),
            }),
            false,
            "sftp://host/",
        ),
        (
            "a search result's go to file",
            Msg::OpenAt {
                location: local("/found"),
                cursor: None,
                new_tab: false,
            },
            false,
            "/found",
        ),
        (
            "browsing inside an archive",
            Msg::Navigate(Location::Archive {
                container: Box::new(local("/a/z.zip")),
                inner: crate::location::ArchivePath(std::path::PathBuf::new()),
            }),
            false,
            "z.zip",
        ),
        ("Back", Msg::HistoryBack, false, "/x"),
        (
            "a jump back in the history",
            Msg::HistoryJump {
                backwards: true,
                steps: 1,
            },
            false,
            "/x",
        ),
        ("Forward", Msg::HistoryForward, true, "/a"),
    ];
    for (name, msg, back_first, expected) in cases {
        let mut state = walked(TabLock::Fixed, back_first);
        let home = state.active_tab().location.clone();
        let locked_id = state.active_tab().id;
        let tabs_before = state.panel(state.active).tabs.len();
        let effects = update(&mut state, msg);
        let panel = state.panel(state.active);
        assert_eq!(panel.tabs.len(), tabs_before + 1, "{name}: a new tab");
        assert_eq!(
            panel.tabs[0].id, locked_id,
            "{name}: the locked tab stays first"
        );
        assert_eq!(
            panel.tabs[0].location, home,
            "{name}: the locked tab keeps its folder"
        );
        assert_eq!(panel.tabs[0].lock, TabLock::Fixed, "{name}");
        assert_eq!(
            panel.active_tab, 1,
            "{name}: the new tab is next to it and shown"
        );
        let new_tab = panel.active_tab();
        assert_eq!(
            new_tab.lock,
            TabLock::Unlocked,
            "{name}: the new tab is not locked"
        );
        assert!(
            new_tab.location.to_string().contains(expected) || new_tab.location == local(expected),
            "{name}: {} should be {expected}",
            new_tab.location
        );
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::LoadListing { tab_id, location, .. }
                    if *tab_id == new_tab.id && *location == new_tab.location
            )),
            "{name}: the new tab's folder is listed"
        );
        assert!(
            !effects.iter().any(|effect| matches!(
                effect,
                Effect::LoadListing { tab_id, .. } if *tab_id == locked_id
            )),
            "{name}: the locked tab is not read again"
        );
    }
}

#[test]
fn the_new_tab_of_a_diverted_navigation_has_the_locked_tabs_history() {
    let mut state = walked(TabLock::Fixed, false);
    let effects = update(&mut state, Msg::Navigate(local("/a/sub")));
    finish_active(&mut state, &effects);
    // Back in the new tab goes to the locked folder, then on in its history.
    let effects = update(&mut state, Msg::HistoryBack);
    finish_active(&mut state, &effects);
    assert_eq!(state.active_tab().location, local("/a"));
    assert_eq!(state.panel(state.active).tabs.len(), 2);
}

#[test]
fn a_navigation_that_goes_nowhere_does_not_open_a_tab() {
    let mut state = walked(TabLock::Fixed, false);
    // A refresh and a navigation to the folder itself stay in the tab.
    update(&mut state, Msg::Refresh);
    update(&mut state, Msg::Navigate(local("/a")));
    update(
        &mut state,
        Msg::OpenAt {
            location: local("/a"),
            cursor: None,
            new_tab: false,
        },
    );
    // No Forward history, no way up from the root.
    update(&mut state, Msg::HistoryForward);
    update(
        &mut state,
        Msg::HistoryJump {
            backwards: false,
            steps: 2,
        },
    );
    assert_eq!(state.panel(state.active).tabs.len(), 1);
    assert_eq!(state.active_tab().location, local("/a"));
    assert_eq!(state.active_tab().lock, TabLock::Fixed);
    let mut root = AppState::default();
    go(&mut root, "/");
    update(&mut root, Msg::ToggleTabLock(TabLock::Fixed));
    update(&mut root, Msg::GoParent);
    assert_eq!(root.panel(root.active).tabs.len(), 1);
}

#[test]
fn a_tab_refresh_by_the_system_keeps_the_locked_tab() {
    let mut state = walked(TabLock::Fixed, false);
    let (side, tab_id) = (state.active, state.active_tab().id);
    update(&mut state, Msg::RefreshTab { side, tab_id });
    assert_eq!(locations(&state), [local("/a")]);
}

#[test]
fn the_folder_of_a_locked_tab_being_deleted_leaves_the_tab_where_it_is() {
    let mut state = walked(TabLock::Fixed, false);
    let (side, tab_id) = (state.active, state.active_tab().id);
    let r#gen = generation(&update(&mut state, Msg::Refresh));
    update(
        &mut state,
        Msg::ListingFailed {
            side,
            tab_id,
            r#gen,
            message: "gone".into(),
            diagnosis: None,
            denied: false,
            unconnected: false,
        },
    );
    assert_eq!(state.active_tab().location, local("/a"));
    assert_eq!(state.active_tab().lock, TabLock::Fixed);
    // The way out is a new tab.
    update(&mut state, Msg::GoParent);
    assert_eq!(locations(&state), [local("/a"), local("/")]);
}

#[test]
fn a_locked_tab_is_not_closed_until_it_is_unlocked() {
    for kind in [TabLock::Fixed, TabLock::Roaming] {
        let mut state = AppState::default();
        go(&mut state, "/a");
        update(&mut state, Msg::OpenTab);
        let side = state.active;
        update(&mut state, Msg::SelectTab { side, index: 0 });
        update(&mut state, Msg::ToggleTabLock(kind));
        let (side, tab_id) = (state.active, state.active_tab().id);
        let effects = update(&mut state, Msg::CloseTab { side, tab_id });
        assert_eq!(effects.len(), 0);
        assert_eq!(state.panel(side).tabs.len(), 2, "{kind:?}");
        update(&mut state, Msg::ToggleTabLock(kind));
        update(&mut state, Msg::CloseTab { side, tab_id });
        assert_eq!(state.panel(side).tabs.len(), 1, "{kind:?}");
    }
}

#[test]
fn toggling_a_lock_sets_switches_and_clears_it() {
    let mut state = AppState::default();
    go(&mut state, "/a");
    update(&mut state, Msg::ToggleTabLock(TabLock::Fixed));
    assert_eq!(state.active_tab().lock, TabLock::Fixed);
    assert_eq!(state.active_tab().lock_home, Some(local("/a")));
    update(&mut state, Msg::ToggleTabLock(TabLock::Roaming));
    assert_eq!(state.active_tab().lock, TabLock::Roaming);
    update(&mut state, Msg::ToggleTabLock(TabLock::Roaming));
    assert_eq!(state.active_tab().lock, TabLock::Unlocked);
    assert_eq!(state.active_tab().lock_home, None);
    update(&mut state, Msg::ToggleTabLock(TabLock::Fixed));
    update(&mut state, Msg::ToggleTabLock(TabLock::Unlocked));
    assert_eq!(state.active_tab().lock, TabLock::Unlocked);
}

#[test]
fn a_tab_opened_from_a_locked_tab_is_not_locked() {
    let mut state = walked(TabLock::Fixed, false);
    update(&mut state, Msg::OpenTab);
    assert_eq!(state.active_tab().lock, TabLock::Unlocked);
    assert_eq!(state.active_tab().lock_home, None);
    let side = state.active;
    update(&mut state, Msg::SelectTab { side, index: 0 });
    update(&mut state, Msg::OpenTabAt(local("/b")));
    assert_eq!(state.active_tab().lock, TabLock::Unlocked);
    assert_eq!(state.panel(state.active).tabs[0].lock, TabLock::Fixed);
}

#[test]
fn a_roaming_tab_moves_and_returns_to_its_folder_when_switched_to_again() {
    let mut state = walked(TabLock::Roaming, false);
    let side = state.active;
    // It changes folders like any tab.
    go(&mut state, "/a/sub");
    assert_eq!(locations(&state), [local("/a/sub")]);
    update(&mut state, Msg::OpenTabAt(local("/other")));
    assert_eq!(state.panel(side).tabs.len(), 2);
    // Switched to again: back in its folder.
    update(&mut state, Msg::SelectTab { side, index: 0 });
    assert_eq!(state.active_tab().location, local("/a"));
    assert_eq!(state.active_tab().lock, TabLock::Roaming);
    // Selecting the tab already shown does not move it.
    go(&mut state, "/a/other");
    update(&mut state, Msg::SelectTab { side, index: 0 });
    assert_eq!(state.active_tab().location, local("/a/other"));
}

#[test]
fn a_tab_adopted_from_another_window_keeps_its_state_and_lock() {
    let mut source = walked(TabLock::Fixed, false);
    update(&mut source, Msg::SetViewMode("brief".into()));
    let tab = source.active_tab().clone();
    let mut target = AppState::default();
    go(&mut target, "/t");
    let effects = update(
        &mut target,
        Msg::AdoptTab {
            side: Side::Right,
            tab: Box::new(tab.clone()),
            position: 0,
            replace: false,
        },
    );
    let panel = target.panel(Side::Right);
    assert_eq!(panel.tabs.len(), 2);
    assert_eq!(panel.active_tab, 0);
    let adopted = panel.active_tab();
    assert_eq!(target.active, Side::Right);
    assert_eq!(adopted.location, tab.location);
    assert_eq!(adopted.lock, TabLock::Fixed);
    assert_eq!(adopted.view_mode, "brief");
    assert_eq!(
        adopted.history.back_entries().collect::<Vec<_>>(),
        tab.history.back_entries().collect::<Vec<_>>()
    );
    assert_ne!(adopted.id, tab.id.wrapping_add(1_000_000));
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::LoadListing { tab_id, location, .. }
            if *tab_id == adopted.id && *location == tab.location
    )));
    // `replace` leaves the adopted tab alone in the panel.
    let mut fresh = AppState::default();
    update(
        &mut fresh,
        Msg::AdoptTab {
            side: Side::Left,
            tab: Box::new(tab),
            position: 0,
            replace: true,
        },
    );
    assert_eq!(fresh.panel(Side::Left).tabs.len(), 1);
    assert_eq!(fresh.panel(Side::Left).active_tab().lock, TabLock::Fixed);
}

#[test]
fn detaching_a_tab_takes_it_out_even_when_locked_and_replaces_the_last_one() {
    let mut state = AppState::default();
    go(&mut state, "/a");
    update(&mut state, Msg::ToggleTabLock(TabLock::Fixed));
    let side = state.active;
    let tab_id = state.active_tab().id;
    update(&mut state, Msg::OpenTab);
    update(&mut state, Msg::DetachTab { side, tab_id });
    assert_eq!(state.panel(side).tabs.len(), 1);
    assert!(state.panel(side).closed_tabs.is_empty());
    assert_ne!(state.active_tab().id, tab_id);
    // The only tab of a panel leaves a new one in the same folder.
    let only = state.active_tab().id;
    let location = state.active_tab().location.clone();
    let effects = update(&mut state, Msg::DetachTab { side, tab_id: only });
    assert_eq!(state.panel(side).tabs.len(), 1);
    assert_ne!(state.active_tab().id, only);
    assert_eq!(state.active_tab().location, location);
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::LoadListing { .. }))
    );
}

/// Two tabs on the left, the first shown: a second one that was never read, as
/// after a start, or one that may change folders and has left its own.
fn with_a_second_tab(roaming: bool) -> (AppState, TabId) {
    let mut state = AppState::default();
    go(&mut state, "/a");
    let mut second = TabState::new(local("/b"), 100);
    if roaming {
        second.lock = TabLock::Roaming;
        second.lock_home = Some(local("/b"));
        second.location = local("/b/sub");
        second.load = LoadState::Loaded { r#gen: 0 };
    }
    state.panel_mut(Side::Left).tabs.push(second);
    (state, 100)
}

/// The folder the effects read for the tab `tab_id` of the left panel.
fn read_for(effects: &[Effect], tab_id: TabId) -> Vec<Location> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::LoadListing {
                side: Side::Left,
                tab_id: id,
                location,
                ..
            } if *id == tab_id => Some(location.clone()),
            _ => None,
        })
        .collect()
}

/// A way to make the second tab the shown one, given the first tab's id.
type Way = fn(TabId) -> Msg;

#[test]
fn a_tab_that_becomes_the_shown_one_is_read_and_returns_to_its_folder() {
    let first = |state: &AppState| state.panel(Side::Left).tabs[0].id;
    let ways: [(&str, Way); 4] = [
        ("switched to", |_| Msg::SelectTab {
            side: Side::Left,
            index: 1,
        }),
        ("the shown tab is closed", |tab_id| Msg::CloseTab {
            side: Side::Left,
            tab_id,
        }),
        ("it moves to the other panel", |tab_id| Msg::MoveTab {
            from: Side::Left,
            to: Side::Right,
            tab_id,
            position: 0,
        }),
        ("it leaves for another window", |tab_id| Msg::DetachTab {
            side: Side::Left,
            tab_id,
        }),
    ];
    for (name, way) in ways {
        for roaming in [false, true] {
            let (mut state, second) = with_a_second_tab(roaming);
            let msg = way(first(&state));
            let effects = update(&mut state, msg);
            assert_eq!(
                read_for(&effects, second),
                [local("/b")],
                "{name}, roaming {roaming}"
            );
            let tab = state.panel(Side::Left).active_tab();
            assert_eq!((tab.id, &tab.location), (second, &local("/b")), "{name}");
        }
    }
}

#[test]
fn a_tab_that_stays_the_shown_one_is_not_read_again() {
    let (mut state, second) = with_a_second_tab(false);
    let effects = update(
        &mut state,
        Msg::CloseTab {
            side: Side::Left,
            tab_id: second,
        },
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::LoadListing { .. })),
        "{effects:?}"
    );
}
