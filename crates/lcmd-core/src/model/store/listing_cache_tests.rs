use super::*;
use crate::{Attrs, EntryKind, Listing};
use std::ffi::OsString;

fn file(dir: &str, name: &str) -> Entry {
    Entry {
        name: OsString::from(name),
        location: Location::local(format!("{dir}/{name}")),
        kind: EntryKind::File,
        size: Some(1),
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: crate::Properties::default(),
    }
}

fn key(dir: &str, name: &str) -> EntryKey {
    file(dir, name).key()
}

fn reduce(state: &mut AppState, msg: Msg) -> Vec<Effect> {
    update(state, msg)
}

fn generation(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::LoadListing { r#gen, .. } => Some(*r#gen),
            _ => None,
        })
        .expect("a load")
}

fn ids(state: &AppState) -> (Side, TabId) {
    (state.active, state.active_tab().id)
}

/// Lists `dir` completely in the active tab and returns its generation.
fn list(state: &mut AppState, dir: &str, names: &[&str]) -> u64 {
    let effects = reduce(state, Msg::Navigate(Location::local(dir)));
    let r#gen = generation(&effects);
    finish(state, dir, names, r#gen);
    r#gen
}

fn finish(state: &mut AppState, dir: &str, names: &[&str], r#gen: u64) {
    let (side, tab_id) = ids(state);
    reduce(
        state,
        Msg::ListingChunk {
            side,
            tab_id,
            r#gen,
            entries: names.iter().map(|name| file(dir, name)).collect(),
        },
    );
    reduce(
        state,
        Msg::ListingDone {
            side,
            tab_id,
            r#gen,
        },
    );
}

fn names(state: &AppState) -> Vec<String> {
    state
        .active_tab()
        .listing
        .entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn leaving_a_folder_remembers_its_cursor_and_reported_top() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["one", "two", "three"]);
    let (_, tab_id) = ids(&state);
    let three = file("/a", "three").key();
    update(&mut state, Msg::SetCursor(Some(three.clone())));
    update(
        &mut state,
        Msg::RememberViewTop {
            tab_id,
            location: Location::local("/a"),
            top_key: Some(Box::new(file("/a", "two").key())),
            top_index: 1,
        },
    );
    list(&mut state, "/b", &["x"]);
    // Back to the folder without a named cursor: the remembered one.
    update(&mut state, Msg::Navigate(Location::local("/a")));
    assert_eq!(state.active_tab().cursor, Some(three));
    let pos = state
        .active_tab()
        .view_memory
        .get(&Location::local("/a"))
        .expect("remembered")
        .clone();
    assert_eq!(pos.top_in(&[file("/a", "two").key()]), Some(0));
    // A folder never left has nothing to restore.
    update(&mut state, Msg::Navigate(Location::local("/never")));
    assert_eq!(state.active_tab().cursor, None);
}

/// Puts the cursor on `name` of `dir` and reports `top` (an index) as the
/// first visible row, once the tab has left the folder (as the app does).
fn set_view(state: &mut AppState, dir: &str, cursor: &str, top: usize) {
    update(state, Msg::SetCursor(Some(file(dir, cursor).key())));
    remember_top(state, dir, top);
}

fn remember_top(state: &mut AppState, dir: &str, top: usize) {
    let (_, tab_id) = ids(state);
    update(
        state,
        Msg::RememberViewTop {
            tab_id,
            location: Location::local(dir),
            top_key: None,
            top_index: top,
        },
    );
}

fn cursor_name(state: &AppState) -> Option<String> {
    state
        .active_tab()
        .cursor
        .as_ref()
        .map(|key| key.name.to_string_lossy().into_owned())
}

fn top_of(state: &AppState, dir: &str) -> Option<usize> {
    state
        .active_tab()
        .view_memory
        .get(&Location::local(dir))
        .and_then(|pos| pos.top_index)
}

const NAMES: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

#[test]
fn only_the_folder_left_last_is_restored_by_navigate() {
    let mut state = AppState::default();
    list(&mut state, "/a", &NAMES);
    set_view(&mut state, "/a", "c", 1);
    list(&mut state, "/b", &NAMES);
    remember_top(&mut state, "/a", 1);
    set_view(&mut state, "/b", "d", 2);
    list(&mut state, "/c", &NAMES);
    remember_top(&mut state, "/b", 2);
    set_view(&mut state, "/c", "e", 3);
    // /a was left before /b: it opens as a folder never visited.
    list(&mut state, "/a", &NAMES);
    remember_top(&mut state, "/c", 3);
    assert_eq!(cursor_name(&state), None);
    assert_eq!(top_of(&state, "/a"), None);
    // /c was left last: it is restored.
    list(&mut state, "/c", &NAMES);
    assert_eq!(cursor_name(&state).as_deref(), Some("e"));
    assert_eq!(top_of(&state, "/c"), Some(3));
    // Now /a was left last, and /b is long forgotten.
    list(&mut state, "/b", &NAMES);
    assert_eq!(cursor_name(&state), None);
    list(&mut state, "/a", &NAMES);
    assert_eq!(cursor_name(&state), None);
}

#[test]
fn going_up_restores_each_level_of_the_way_down() {
    let mut state = AppState::default();
    list(&mut state, "/a", &NAMES);
    set_view(&mut state, "/a", "c", 1);
    list(&mut state, "/a/b", &NAMES);
    remember_top(&mut state, "/a", 1);
    set_view(&mut state, "/a/b", "d", 2);
    list(&mut state, "/a/b/c", &NAMES);
    remember_top(&mut state, "/a/b", 2);
    set_view(&mut state, "/a/b/c", "e", 3);
    // Up twice: /a/b, then /a, each as it was left.
    list(&mut state, "/a/b", &NAMES);
    remember_top(&mut state, "/a/b/c", 3);
    assert_eq!(cursor_name(&state).as_deref(), Some("d"));
    assert_eq!(top_of(&state, "/a/b"), Some(2));
    list(&mut state, "/a", &NAMES);
    assert_eq!(cursor_name(&state).as_deref(), Some("c"));
    assert_eq!(top_of(&state, "/a"), Some(1));
}

#[test]
fn jumping_elsewhere_forgets_the_way_down() {
    let mut state = AppState::default();
    list(&mut state, "/a", &NAMES);
    set_view(&mut state, "/a", "c", 1);
    list(&mut state, "/a/b", &NAMES);
    remember_top(&mut state, "/a", 1);
    set_view(&mut state, "/a/b", "d", 2);
    list(&mut state, "/elsewhere", &NAMES);
    remember_top(&mut state, "/a/b", 2);
    list(&mut state, "/a", &NAMES);
    assert_eq!(cursor_name(&state), None);
    assert_eq!(top_of(&state, "/a"), None);
    // Only the folder left last is remembered.
    list(&mut state, "/a/b", &NAMES);
    assert_eq!(cursor_name(&state), None);
}

#[test]
fn the_folder_left_last_is_restored_with_cursor_and_scroll() {
    let mut state = AppState::default();
    list(&mut state, "/a", &NAMES);
    set_view(&mut state, "/a", "e", 2);
    list(&mut state, "/b", &NAMES);
    // The top of /a is reported after the tab has left it.
    remember_top(&mut state, "/a", 2);
    update(&mut state, Msg::Navigate(Location::local("/a")));
    assert_eq!(cursor_name(&state).as_deref(), Some("e"));
    assert_eq!(top_of(&state, "/a"), Some(2));
}

#[test]
fn tabs_and_panels_remember_their_own_folder() {
    let mut state = AppState::default();
    list(&mut state, "/a", &NAMES);
    set_view(&mut state, "/a", "b", 0);
    list(&mut state, "/x", &NAMES);
    // Another tab in the same panel and the other panel.
    update(&mut state, Msg::OpenTab);
    list(&mut state, "/a", &NAMES);
    assert_eq!(cursor_name(&state), None);
    update(&mut state, Msg::SwitchActive);
    list(&mut state, "/a", &NAMES);
    assert_eq!(cursor_name(&state), None);
    update(&mut state, Msg::SwitchActive);
    update(
        &mut state,
        Msg::SelectTab {
            side: Side::Left,
            index: 0,
        },
    );
    update(&mut state, Msg::Navigate(Location::local("/a")));
    assert_eq!(cursor_name(&state).as_deref(), Some("b"));
}

#[test]
fn back_and_forward_restore_each_entry_over_many_steps() {
    let mut state = AppState::default();
    list(&mut state, "/a", &NAMES);
    set_view(&mut state, "/a", "b", 1);
    list(&mut state, "/b", &NAMES);
    remember_top(&mut state, "/a", 1);
    set_view(&mut state, "/b", "d", 2);
    list(&mut state, "/c", &NAMES);
    remember_top(&mut state, "/b", 2);
    set_view(&mut state, "/c", "f", 3);
    let reduce_back = |state: &mut AppState, dir: &str, backwards: bool| {
        let effects = reduce(
            state,
            if backwards {
                Msg::HistoryBack
            } else {
                Msg::HistoryForward
            },
        );
        let r#gen = generation(&effects);
        finish(state, dir, &NAMES, r#gen);
    };
    reduce_back(&mut state, "/b", true);
    remember_top(&mut state, "/c", 3);
    assert_eq!(cursor_name(&state).as_deref(), Some("d"));
    assert_eq!(top_of(&state, "/b"), Some(2));
    reduce_back(&mut state, "/a", true);
    remember_top(&mut state, "/b", 2);
    assert_eq!(cursor_name(&state).as_deref(), Some("b"));
    assert_eq!(top_of(&state, "/a"), Some(1));
    reduce_back(&mut state, "/b", false);
    assert_eq!(cursor_name(&state).as_deref(), Some("d"));
    assert_eq!(top_of(&state, "/b"), Some(2));
    reduce_back(&mut state, "/c", false);
    assert_eq!(cursor_name(&state).as_deref(), Some("f"));
    assert_eq!(top_of(&state, "/c"), Some(3));
}

#[test]
fn a_history_jump_lands_on_the_entry_view() {
    let mut state = AppState::default();
    list(&mut state, "/a", &NAMES);
    set_view(&mut state, "/a", "c", 1);
    list(&mut state, "/b", &NAMES);
    remember_top(&mut state, "/a", 1);
    set_view(&mut state, "/b", "d", 2);
    list(&mut state, "/c", &NAMES);
    remember_top(&mut state, "/b", 2);
    update(
        &mut state,
        Msg::HistoryJump {
            backwards: true,
            steps: 2,
        },
    );
    assert_eq!(cursor_name(&state).as_deref(), Some("c"));
    assert_eq!(top_of(&state, "/a"), Some(1));
}

#[test]
fn returning_to_a_folder_shows_it_at_once_and_swaps_at_done() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["one", "two", "three"]);
    list(&mut state, "/b", &["x"]);

    let effects = reduce(&mut state, Msg::Navigate(Location::local("/a")));
    let r#gen = generation(&effects);
    // The cached entries are on show (sorted), the read is running.
    assert_eq!(names(&state), ["one", "three", "two"]);
    assert_eq!(state.active_tab().load, LoadState::Loading { r#gen });
    assert!(!state.active_tab().listing.complete);
    let (side, tab_id) = ids(&state);

    // Chunks wait; the shown listing does not change and nothing renders.
    let change = update_change(
        &mut state,
        Msg::ListingChunk {
            side,
            tab_id,
            r#gen,
            entries: vec![file("/a", "one"), file("/a", "new")],
        },
    );
    assert!(change.is_none());
    assert_eq!(names(&state), ["one", "three", "two"]);

    reduce(
        &mut state,
        Msg::ListingDone {
            side,
            tab_id,
            r#gen,
        },
    );
    assert_eq!(names(&state), ["new", "one"]);
    assert!(state.active_tab().listing.complete);
    assert_eq!(state.active_tab().load, LoadState::Loaded { r#gen });
    assert!(state.active_tab().fresh.is_none());
}

fn update_change(state: &mut AppState, msg: Msg) -> Option<StateChange> {
    super::reduce(state, msg).1
}

#[test]
fn a_folder_that_was_not_visited_loads_as_before() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["one"]);
    let effects = reduce(&mut state, Msg::Navigate(Location::local("/other")));
    assert!(generation(&effects) > 0);
    assert_eq!(names(&state).len(), 0);
    assert!(state.active_tab().fresh.is_none());
}

#[test]
fn marks_survive_the_swap_when_the_entry_still_exists() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["keep", "gone", "other"]);
    list(&mut state, "/b", &[]);
    let effects = reduce(&mut state, Msg::Navigate(Location::local("/a")));
    let r#gen = generation(&effects);
    let side = state.active;
    // Marked while the cached view is on show.
    reduce(
        &mut state,
        Msg::SetMarks {
            side,
            keys: vec![key("/a", "keep"), key("/a", "gone")],
        },
    );
    assert_eq!(state.active_tab().marks.len(), 2);
    finish(&mut state, "/a", &["keep", "other"], r#gen);
    let marks = &state.active_tab().marks;
    assert_eq!(marks.len(), 1);
    assert!(marks.contains(&key("/a", "keep")));
}

#[test]
fn the_cursor_is_restored_from_the_cached_entries() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["one", "two"]);
    reduce(&mut state, Msg::SetCursor(Some(key("/a", "two"))));
    list(&mut state, "/b", &["x"]);
    reduce(&mut state, Msg::HistoryBack);
    assert_eq!(state.active_tab().location, Location::local("/a"));
    assert_eq!(names(&state), ["one", "two"]);
    assert_eq!(state.active_tab().cursor, Some(key("/a", "two")));
}

#[test]
fn the_shown_entries_follow_the_tabs_sort() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["b", "a", "c"]);
    list(&mut state, "/b", &[]);
    let side = state.active;
    reduce(
        &mut state,
        Msg::SetPanelSort {
            side,
            sort: SortSpec {
                ascending: false,
                ..SortSpec::default()
            },
        },
    );
    reduce(&mut state, Msg::Navigate(Location::local("/a")));
    assert_eq!(names(&state), ["c", "b", "a"]);
}

#[test]
fn a_read_that_fails_half_way_leaves_no_entries() {
    let mut state = AppState::default();
    let effects = reduce(&mut state, Msg::Navigate(Location::local("/a")));
    let r#gen = generation(&effects);
    let (side, tab_id) = ids(&state);
    reduce(
        &mut state,
        Msg::ListingChunk {
            side,
            tab_id,
            r#gen,
            entries: vec![file("/a", "one")],
        },
    );
    assert_eq!(names(&state), ["one"]);
    reduce(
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
    assert_eq!(names(&state), [""; 0]);
    reduce(&mut state, Msg::Navigate(Location::local("/b")));
    reduce(&mut state, Msg::Navigate(Location::local("/a")));
    assert_eq!(names(&state), [""; 0], "nothing was cached");
}

#[test]
fn a_failed_read_drops_the_cache_entry_and_the_shown_entries() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["one"]);
    list(&mut state, "/b", &[]);
    let effects = reduce(&mut state, Msg::Navigate(Location::local("/a")));
    let r#gen = generation(&effects);
    let (side, tab_id) = ids(&state);
    reduce(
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
    assert!(matches!(state.active_tab().load, LoadState::Failed { .. }));
    assert_eq!(names(&state).len(), 0);
    assert!(!state.listing_cache.contains(&Location::local("/a")));
}

#[test]
fn other_locations_are_not_cached() {
    let mut state = AppState::default();
    for location in [
        Location::Remote {
            uri: "sftp://host/x".into(),
        },
        Location::Virtual {
            id: "search:1".into(),
        },
    ] {
        let effects = reduce(&mut state, Msg::Navigate(location.clone()));
        let r#gen = generation(&effects);
        let (side, tab_id) = ids(&state);
        reduce(
            &mut state,
            Msg::ListingChunk {
                side,
                tab_id,
                r#gen,
                entries: vec![file("/x", "f")],
            },
        );
        reduce(
            &mut state,
            Msg::ListingDone {
                side,
                tab_id,
                r#gen,
            },
        );
        list(&mut state, "/elsewhere", &[]);
        assert!(!state.listing_cache.contains(&location));
        reduce(&mut state, Msg::Navigate(location));
        assert!(state.active_tab().fresh.is_none());
    }
}

#[test]
fn a_refresh_starts_from_an_empty_listing() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["one"]);
    reduce(&mut state, Msg::Refresh);
    assert_eq!(names(&state).len(), 0);
    assert!(state.active_tab().fresh.is_none());
}

#[test]
fn a_new_tab_of_a_listed_folder_shows_it_at_once() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["one"]);
    reduce(&mut state, Msg::OpenTab);
    assert_eq!(names(&state), ["one"]);
    assert!(state.active_tab().fresh.is_some());
}

#[test]
fn closing_a_tab_keeps_its_listing_for_later() {
    let mut state = AppState::default();
    reduce(&mut state, Msg::OpenTab);
    list(&mut state, "/c", &["f"]);
    let (side, tab_id) = ids(&state);
    reduce(&mut state, Msg::CloseTab { side, tab_id });
    assert!(state.listing_cache.contains(&Location::local("/c")));
}

#[test]
fn the_cache_evicts_the_oldest_folder_and_stays_within_the_entry_limit() {
    let listing = |dir: &str, count: usize| {
        Arc::new(Listing {
            location: Location::local(dir),
            entries: (0..count)
                .map(|index| Arc::new(file(dir, &index.to_string())))
                .collect(),
            generation: 1,
            complete: true,
        })
    };
    let sort = SortSpec::default();
    let mut cache = crate::ListingCache::with_limits(3, 10);
    for dir in ["/1", "/2", "/3"] {
        cache.insert(listing(dir, 2), sort.clone(), None);
    }
    // Using /1 makes /2 the oldest.
    assert!(cache.get(&Location::local("/1")).is_some());
    cache.insert(listing("/4", 2), sort.clone(), None);
    assert!(!cache.contains(&Location::local("/2")));
    assert!(cache.contains(&Location::local("/1")));
    assert_eq!(cache.len(), 3);
    // The entry total is bounded too: /5 pushes out the oldest until it fits.
    cache.insert(listing("/5", 8), sort.clone(), None);
    assert!(cache.total_entries() <= 10);
    assert!(cache.contains(&Location::local("/5")));
    assert!(!cache.contains(&Location::local("/3")));
    // Replacing a folder does not count it twice.
    cache.insert(listing("/5", 3), sort.clone(), None);
    assert_eq!(cache.total_entries(), 2 + 3);
    // Too big for the whole cache, incomplete and non-local: ignored.
    cache.insert(listing("/huge", 11), sort.clone(), None);
    assert!(!cache.contains(&Location::local("/huge")));
    let mut partial = (*listing("/partial", 1)).clone();
    partial.complete = false;
    cache.insert(Arc::new(partial), sort.clone(), None);
    assert!(!cache.contains(&Location::local("/partial")));
}

/// Every closed tab used to keep all entries of its folder for the session.
#[test]
fn a_closed_tab_does_not_keep_its_entries() {
    let mut state = AppState::default();
    reduce(&mut state, Msg::OpenTab);
    list(&mut state, "/c", &["f"]);
    let entry = Arc::downgrade(&state.active_tab().listing.entries[0]);
    let (side, tab_id) = ids(&state);
    reduce(&mut state, Msg::CloseTab { side, tab_id });
    state.listing_cache.remove(&Location::local("/c"));
    assert!(entry.upgrade().is_none());
    reduce(&mut state, Msg::ReopenClosedTab);
    assert_eq!(state.active_tab().location, Location::local("/c"));
}

/// After a big delete the cache used to keep the entries of the deleted files
/// for as long as the folder was on show.
#[test]
fn the_cache_lets_go_of_the_entries_of_a_folder_that_was_emptied() {
    let mut state = AppState::default();
    list(&mut state, "/a", &["1", "2", "3", "4", "5"]);
    let entries: Vec<_> = state.active_tab().listing.entries.clone();
    let gone: Vec<_> = entries.iter().take(4).map(Arc::downgrade).collect();
    let keys: Vec<_> = entries.iter().map(|entry| entry.key()).collect();
    drop(entries);
    let (side, tab_id) = ids(&state);
    let r#gen = state.active_tab().listing.generation;
    let remove = |state: &mut AppState, keys: &[crate::EntryKey]| {
        reduce(
            state,
            Msg::ListingDelta {
                side,
                tab_id,
                r#gen,
                removed: keys.to_vec(),
                upserted: Vec::new(),
            },
        );
    };
    // A small change leaves the cache as the folder was read.
    remove(&mut state, &keys[..1]);
    assert_eq!(state.listing_cache.total_entries(), 5);
    remove(&mut state, &keys[1..4]);
    assert_eq!(state.listing_cache.total_entries(), 1);
    assert!(gone.iter().all(|entry| entry.upgrade().is_none()));
}

#[test]
fn a_panel_leaves_out_the_unfinished_items_of_this_process() {
    let pid = std::process::id();
    let other = pid.wrapping_add(1);
    let start = format!(".lcmd-part-{pid}-1");
    let middle = format!("a.txt.lcmd-part-{pid}-1");
    let theirs = format!(".lcmd-part-{other}-1");
    let mut state = AppState::default();
    list(&mut state, "/a", &[&start, &middle, &theirs, "a.txt"]);
    assert_eq!(names(&state), [theirs.as_str(), "a.txt"]);

    // What the folder watcher reports.
    let (side, tab_id) = ids(&state);
    let r#gen = state.active_tab().listing.generation;
    reduce(
        &mut state,
        Msg::ListingDelta {
            side,
            tab_id,
            r#gen,
            removed: Vec::new(),
            upserted: vec![file("/a", &start), file("/a", &middle), file("/a", "b.txt")],
        },
    );
    assert_eq!(names(&state), [theirs.as_str(), "a.txt", "b.txt"]);
}

#[test]
fn a_branch_view_leaves_out_what_lies_in_unfinished_folders_and_results_do_not() {
    let pid = std::process::id();
    let inside = file(&format!("/a/.lcmd-part-{pid}-x"), "plain.txt");
    let branch = Location::Virtual {
        id: format!("{}1", crate::vfs::branch::BRANCH_ID_PREFIX),
    };
    let results = Location::Virtual {
        id: "search-1".to_owned(),
    };
    assert!(super::listing::is_left_out(&branch, &inside));
    assert!(!super::listing::is_left_out(
        &branch,
        &file("/a", "plain.txt")
    ));
    // A folder itself shown from inside is not asked about its path.
    assert!(!super::listing::is_left_out(
        &Location::local("/a"),
        &inside
    ));
    let own = file("/a", &format!(".lcmd-part-{pid}-1"));
    assert!(!super::listing::is_left_out(&results, &own));
}
