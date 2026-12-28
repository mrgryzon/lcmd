//! Slow reads, cancelling them, and folders that disappear.

#![allow(clippy::assert_is_empty)]

use std::time::Duration;

use super::*;
use crate::{
    Attrs, Entry, EntryKind, Msg,
    state::{TabLock, TabState},
    update,
};

fn local(path: &str) -> Location {
    Location::local(path)
}

fn entry(path: &str) -> Entry {
    let path = std::path::Path::new(path);
    Entry {
        name: path.file_name().unwrap().to_os_string(),
        location: Location::local(path),
        kind: EntryKind::Dir,
        size: None,
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: crate::Properties::default(),
    }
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

fn ids(state: &AppState) -> (Side, TabId) {
    (state.active, state.active_tab().id)
}

fn list(state: &mut AppState, effects: &[Effect], entries: &[&str]) {
    let (side, tab_id) = ids(state);
    let r#gen = generation(effects);
    update(
        state,
        Msg::ListingChunk {
            side,
            tab_id,
            r#gen,
            entries: entries.iter().map(|path| entry(path)).collect(),
        },
    );
    update(
        state,
        Msg::ListingDone {
            side,
            tab_id,
            r#gen,
        },
    );
}

fn go(state: &mut AppState, path: &str, entries: &[&str]) {
    let effects = update(state, Msg::Navigate(local(path)));
    list(state, &effects, entries);
}

/// `/x` then `/x/a` (holding `/x/a/f`).
fn walked() -> AppState {
    let mut state = AppState::default();
    go(&mut state, "/x", &["/x/a", "/x/b", "/x/c"]);
    go(&mut state, "/x/a", &["/x/a/f"]);
    state
}

#[test]
fn a_stalled_read_says_so_and_is_given_up_only_when_it_shows_nothing() {
    let remote = Location::Remote {
        uri: "sftp://host/a".into(),
    };
    let archive = Location::Archive {
        container: Box::new(local("/a.zip")),
        inner: crate::location::ArchivePath(std::path::PathBuf::new()),
    };
    let secs = Duration::from_secs;
    for (location, quiet, rows, expected) in [
        (&remote, secs(9), false, Stall::Fine),
        (&remote, STILL_WAITING_AFTER, false, Stall::Waiting),
        (&remote, secs(59), false, Stall::Waiting),
        (&remote, GIVE_UP_AFTER, false, Stall::GiveUp),
        (&remote, secs(600), true, Stall::Waiting),
        (&local("/mnt"), GIVE_UP_AFTER, false, Stall::GiveUp),
        (&archive, secs(600), false, Stall::Fine),
    ] {
        let found = stall(location, quiet, rows, false);
        assert_eq!(found, expected, "{location} {quiet:?}");
    }
    assert_eq!(stall(&remote, secs(600), false, true), Stall::Waiting);
}

#[test]
fn waiting_is_shown_until_the_next_entries_arrive() {
    let mut state = walked();
    let effects = update(&mut state, Msg::Navigate(local("/y")));
    let (side, tab_id) = ids(&state);
    let r#gen = generation(&effects);
    update(
        &mut state,
        Msg::ListingWaiting {
            side,
            tab_id,
            r#gen,
        },
    );
    assert!(state.active_tab().waiting);
    update(
        &mut state,
        Msg::ListingChunk {
            side,
            tab_id,
            r#gen,
            entries: vec![entry("/y/f")],
        },
    );
    assert!(!state.active_tab().waiting);
}

/// Cancelling goes back to what was on show, whatever led there, and the late
/// results of the cancelled read change nothing.
#[test]
#[allow(clippy::type_complexity)]
fn cancelling_goes_back_to_the_folder_shown_before() {
    let cases: [(&str, fn(&mut AppState) -> Vec<Effect>); 4] = [
        ("enter", |state| {
            update(state, Msg::Navigate(local("/x/a/slow")))
        }),
        ("parent", |state| update(state, Msg::GoParent)),
        ("back", |state| update(state, Msg::HistoryBack)),
        ("refresh", |state| update(state, Msg::Refresh)),
    ];
    for (name, start) in cases {
        let mut state = walked();
        let history: Vec<_> = state.active_tab().history.back_entries().cloned().collect();
        let effects = start(&mut state);
        let r#gen = generation(&effects);
        let (side, tab_id) = ids(&state);
        let effects = update(&mut state, Msg::CancelLoad { side, tab_id });
        assert!(
            effects.contains(&Effect::CancelListing {
                side,
                tab_id,
                r#gen
            }),
            "{name}: {effects:?}"
        );
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::WatchFolder { location, .. } if *location == local("/x/a")
            )),
            "{name}: {effects:?}"
        );
        for late in [
            Msg::ListingChunk {
                side,
                tab_id,
                r#gen,
                entries: vec![entry("/late")],
            },
            Msg::ListingDone {
                side,
                tab_id,
                r#gen,
            },
        ] {
            update(&mut state, late);
        }
        let tab = state.active_tab();
        assert_eq!(tab.location, local("/x/a"), "{name}");
        assert!(matches!(tab.load, LoadState::Loaded { .. }), "{name}");
        assert_eq!(tab.listing.entries.len(), 1, "{name}");
        assert_eq!(
            tab.history.back_entries().cloned().collect::<Vec<_>>(),
            history,
            "{name}"
        );
    }
}

#[test]
fn cancelling_with_nothing_before_shows_that_it_was_cancelled() {
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    let (side, tab_id) = ids(&state);
    update(&mut state, Msg::CancelLoad { side, tab_id });
    assert!(matches!(state.active_tab().load, LoadState::Failed { .. }));
}

#[test]
fn a_gone_folder_is_checked_and_left_for_its_parent() {
    let mut state = walked();
    let (side, tab_id) = ids(&state);
    let location = local("/x/a");
    let effects = update(
        &mut state,
        Msg::FolderVanished {
            side,
            tab_id,
            location: location.clone(),
        },
    );
    assert_eq!(
        effects,
        [Effect::CheckFolder {
            side,
            tab_id,
            location: location.clone(),
            seen_gone: true
        }]
    );
    let effects = update(
        &mut state,
        Msg::FolderGone {
            side,
            tab_id,
            location: location.clone(),
            parent: local("/x"),
        },
    );
    assert!(effects.contains(&Effect::NotifyFolderGone { gone: location }));
    list(&mut state, &effects, &["/x/b", "/x/c"]);
    let tab = state.active_tab();
    assert_eq!(tab.location, local("/x"));
    // Where the gone folder was.
    assert_eq!(tab.cursor.as_ref().unwrap().location, local("/x/b"));
}

#[test]
fn a_folder_that_is_back_is_read_again_only_once() {
    let mut state = walked();
    let (side, tab_id) = ids(&state);
    let back = || Msg::FolderBack {
        side,
        tab_id,
        location: local("/x/a"),
    };
    let effects = update(&mut state, back());
    assert_eq!(generation(&effects), state.active_tab().listing.generation);
    assert!(update(&mut state, back()).is_empty());
}

#[test]
fn what_was_never_shown_keeps_its_error_page() {
    let mut state = walked();
    let effects = update(&mut state, Msg::Navigate(local("/typed/wrongly")));
    let (side, tab_id) = ids(&state);
    update(
        &mut state,
        Msg::ListingFailed {
            side,
            tab_id,
            r#gen: generation(&effects),
            message: "not found".into(),
            diagnosis: None,
            denied: false,
            unconnected: false,
        },
    );
    let effects = update(
        &mut state,
        Msg::FolderVanished {
            side,
            tab_id,
            location: local("/typed/wrongly"),
        },
    );
    assert!(effects.is_empty());
}

#[test]
fn a_hidden_tab_is_checked_when_it_is_shown() {
    let mut state = walked();
    let (side, hidden) = ids(&state);
    update(&mut state, Msg::OpenTab);
    assert!(
        update(
            &mut state,
            Msg::FolderVanished {
                side,
                tab_id: hidden,
                location: local("/x/a"),
            },
        )
        .is_empty()
    );
    let effects = update(&mut state, Msg::SelectTab { side, index: 0 });
    assert!(
        effects.contains(&Effect::CheckFolder {
            side,
            tab_id: hidden,
            location: local("/x/a"),
            seen_gone: true
        }),
        "{effects:?}"
    );
}

#[test]
fn a_locked_tab_keeps_its_folder() {
    let mut state = walked();
    update(&mut state, Msg::ToggleTabLock(TabLock::Fixed));
    let (side, tab_id) = ids(&state);
    let effects = update(
        &mut state,
        Msg::FolderVanished {
            side,
            tab_id,
            location: local("/x/a"),
        },
    );
    // Read again, so that the error page says what happened.
    assert_eq!(generation(&effects), state.active_tab().listing.generation);
    assert!(
        update(
            &mut state,
            Msg::FolderGone {
                side,
                tab_id,
                location: local("/x/a"),
                parent: local("/x"),
            },
        )
        .is_empty()
    );
    let tab: &TabState = state.active_tab();
    assert_eq!(tab.location, local("/x/a"));
}

#[test]
fn a_restored_tab_leaves_a_gone_folder_without_keeping_it_in_history() {
    let gone = Location::local("/a/gone");
    let mut state = AppState::new(gone.clone(), Location::local("/b"));
    let tab_id = state.panel(Side::Left).active_tab().id;
    let parent = Location::local("/a");
    let msg = Msg::SavedFolderGone {
        side: Side::Left,
        tab_id,
        location: gone.clone(),
        parent: parent.clone(),
    };
    let effects = update(&mut state, msg.clone());
    let tab = state.panel(Side::Left).active_tab();
    assert_eq!(tab.location, parent);
    assert_eq!(tab.history.back_entries().count(), 0);
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::LoadListing { .. }))
    );
    // Once it is elsewhere the answer is too late.
    assert_eq!(update(&mut state, msg), Vec::new());
}
