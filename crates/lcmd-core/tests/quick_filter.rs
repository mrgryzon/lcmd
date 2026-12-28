use std::ffi::OsString;

use lcmd_core::{
    AppState, Attrs, Entry, EntryKind, Location, Mask, Msg, Side, StateChange, Store,
    state::tab::{QuickFilterMode, QuickFilterState},
    update,
};

fn entry(name: &str, hidden: bool) -> Entry {
    Entry {
        name: OsString::from(name),
        location: Location::local(format!("/work/{name}")),
        kind: EntryKind::File,
        size: None,
        modified: None,
        created: None,
        attrs: Attrs {
            hidden,
            ..Attrs::default()
        },
        content_type: None,
        extra: lcmd_core::Properties::default(),
    }
}

fn visible(state: &AppState, side: Side) -> Vec<String> {
    state
        .panel(side)
        .active_tab()
        .visible_entries()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

fn set_filter(state: &mut AppState, side: Side, query: &str, mode: QuickFilterMode) {
    update(
        state,
        Msg::SetQuickFilter {
            side,
            query: query.into(),
            mode,
        },
    );
}

#[test]
fn matching_modes_are_case_insensitive_and_empty_matches_all() {
    for (mode, query, yes, no) in [
        (QuickFilterMode::StartsWith, "AL", "alpha.txt", "beta.txt"),
        (QuickFilterMode::EndsWith, ".TXT", "alpha.txt", "alpha.md"),
        (QuickFilterMode::Contains, "PH", "alpha.txt", "beta.txt"),
        (
            QuickFilterMode::Regex,
            r"^AL.*\.TXT$",
            "alpha.txt",
            "beta.txt",
        ),
    ] {
        let filter = QuickFilterState::new(query.into(), mode);
        assert!(filter.matches(yes), "{mode:?}");
        assert!(!filter.matches(no), "{mode:?}");
        assert_eq!(filter.error(), None);
        assert!(QuickFilterState::new(String::new(), mode).matches("anything"));
    }
}

#[test]
fn invalid_regex_is_reported_and_does_not_hide_entries() {
    let bad = QuickFilterState::new("[".into(), QuickFilterMode::Regex);
    assert!(bad.error().is_some());
    assert!(bad.matches("anything"));
    let repaired = QuickFilterState::new("^a".into(), QuickFilterMode::Regex);
    assert!(repaired.error().is_none());
    assert!(!repaired.matches("beta"));
}

#[test]
fn disable_clears_the_panel_filter_without_touching_the_other_panel() {
    let mut state = AppState::new(Location::local("/left"), Location::local("/right"));
    set_filter(&mut state, Side::Left, "al", QuickFilterMode::Contains);
    set_filter(&mut state, Side::Right, "be", QuickFilterMode::EndsWith);
    update(&mut state, Msg::OpenTab);
    update(&mut state, Msg::DisableQuickFilter(Side::Left));
    for tab in &state.panel(Side::Left).tabs {
        assert!(!tab.filter.quick_filter.enabled());
        assert_eq!(tab.filter.quick_filter.query(), "");
    }
    assert_eq!(
        state
            .panel(Side::Right)
            .active_tab()
            .filter
            .quick_filter
            .query(),
        "be"
    );
    assert!(
        state
            .panel(Side::Right)
            .active_tab()
            .filter
            .quick_filter
            .enabled()
    );
}

#[test]
fn quick_filter_mode_config_round_trips_and_rejects_unknown_values() {
    let config: lcmd_core::Config = toml::from_str("").unwrap();
    assert_eq!(
        config.general.quick_filter_mode,
        QuickFilterMode::StartsWith
    );
    for mode in ["starts_with", "ends_with", "contains", "regex"] {
        let input = format!("[general]\nquick_filter_mode = \"{mode}\"");
        let config: lcmd_core::Config = toml::from_str(&input).unwrap();
        assert_eq!(config.general.quick_filter_mode.as_str(), mode);
        assert_eq!(
            toml::from_str::<lcmd_core::Config>(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }
    assert!(
        toml::from_str::<lcmd_core::Config>("[general]\nquick_filter_mode = \"unknown\"").is_err()
    );
}

#[test]
fn filter_combines_with_existing_filters_and_targets_a_panel() {
    let mut store = Store::new(AppState::new(
        Location::local("/work"),
        Location::local("/right"),
    ));
    let changes = store.subscribe();
    store.dispatch(Msg::Refresh);
    store.dispatch(Msg::ListingChunk {
        side: Side::Left,
        tab_id: 0,
        r#gen: 1,
        entries: vec![
            entry("alpha.txt", false),
            entry("beta.txt", false),
            entry(".alpha", true),
        ],
    });
    store.dispatch(Msg::ListingDone {
        side: Side::Left,
        tab_id: 0,
        r#gen: 1,
    });
    store.dispatch(Msg::ToggleHidden);
    store.dispatch(Msg::SetFilter(Mask::parse("*.txt").unwrap()));
    while changes.try_recv().is_ok() {}
    store.dispatch(Msg::SetQuickFilter {
        side: Side::Left,
        query: "AL".into(),
        mode: QuickFilterMode::Contains,
    });
    assert_eq!(
        changes.try_recv().unwrap(),
        StateChange::ListingChanged {
            side: Side::Left,
            tab_id: 0
        }
    );
    assert_eq!(visible(store.state(), Side::Left), ["alpha.txt"]);
    assert_eq!(
        store.state().active_tab().cursor.as_ref().unwrap().name,
        "alpha.txt"
    );
    store.dispatch(Msg::SetQuickFilter {
        side: Side::Right,
        query: "beta".into(),
        mode: QuickFilterMode::EndsWith,
    });
    assert_eq!(store.state().active, Side::Left);
    assert_eq!(store.state().active_tab().filter.quick_filter.query(), "AL");
    assert_eq!(
        store
            .state()
            .panel(Side::Right)
            .active_tab()
            .filter
            .quick_filter
            .query(),
        "beta"
    );
    store.dispatch(Msg::SetQuickFilter {
        side: Side::Left,
        query: "[".into(),
        mode: QuickFilterMode::Regex,
    });
    assert!(
        store
            .state()
            .active_tab()
            .filter
            .quick_filter
            .error()
            .is_some()
    );
    assert_eq!(
        visible(store.state(), Side::Left),
        ["alpha.txt", "beta.txt"]
    );
}

#[test]
fn listing_updates_and_marking_use_visible_entries() {
    let mut state = AppState::new(Location::local("/work"), Location::local("/right"));
    update(&mut state, Msg::Refresh);
    set_filter(&mut state, Side::Left, ".txt", QuickFilterMode::EndsWith);
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![
                entry("a.md", false),
                entry("b.txt", false),
                entry("c.txt", false),
            ],
        },
    );
    update(
        &mut state,
        Msg::ListingDone {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
        },
    );
    assert_eq!(visible(&state, Side::Left), ["b.txt", "c.txt"]);
    assert_eq!(state.active_tab().cursor.as_ref().unwrap().name, "b.txt");
    update(&mut state, Msg::SetCursor(Some(entry("a.md", false).key())));
    assert_eq!(state.active_tab().cursor.as_ref().unwrap().name, "b.txt");
    update(&mut state, Msg::InvertMarks);
    assert_eq!(state.active_tab().marks.len(), 2);
    update(
        &mut state,
        Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            removed: vec![entry("b.txt", false).key()],
            upserted: vec![entry("d.md", false)],
        },
    );
    assert_eq!(state.active_tab().cursor.as_ref().unwrap().name, "c.txt");
    set_filter(&mut state, Side::Left, ".rs", QuickFilterMode::EndsWith);
    assert!(state.active_tab().cursor.is_none());
    update(
        &mut state,
        Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            removed: vec![],
            upserted: vec![entry("new.rs", false)],
        },
    );
    assert_eq!(state.active_tab().cursor.as_ref().unwrap().name, "new.rs");
    set_filter(&mut state, Side::Left, "", QuickFilterMode::EndsWith);
    assert_eq!(
        visible(&state, Side::Left),
        ["a.md", "c.txt", "d.md", "new.rs"]
    );
}

#[test]
fn filters_follow_panels_through_tab_operations() {
    let mut state = AppState::default();
    set_filter(&mut state, Side::Left, "left", QuickFilterMode::Contains);
    set_filter(&mut state, Side::Right, "right", QuickFilterMode::EndsWith);
    update(&mut state, Msg::OpenTab);
    let new_tab_id = state.active_tab().id;
    set_filter(
        &mut state,
        Side::Left,
        "changed",
        QuickFilterMode::StartsWith,
    );
    update(
        &mut state,
        Msg::SelectTab {
            side: Side::Left,
            index: 0,
        },
    );
    assert_eq!(state.active_tab().filter.quick_filter.query(), "changed");
    update(
        &mut state,
        Msg::MoveTab {
            from: Side::Left,
            to: Side::Right,
            tab_id: new_tab_id,
            position: 0,
        },
    );
    assert_eq!(state.active_tab().filter.quick_filter.query(), "right");
    assert_eq!(
        state
            .panel(Side::Left)
            .active_tab()
            .filter
            .quick_filter
            .query(),
        "changed"
    );
    update(
        &mut state,
        Msg::CloseTab {
            side: Side::Right,
            tab_id: new_tab_id,
        },
    );
    set_filter(&mut state, Side::Right, "updated", QuickFilterMode::Regex);
    update(&mut state, Msg::ReopenClosedTab);
    assert_eq!(state.active_tab().filter.quick_filter.query(), "updated");
    let last_left = state.panel(Side::Left).active_tab().id;
    update(
        &mut state,
        Msg::MoveTab {
            from: Side::Left,
            to: Side::Right,
            tab_id: last_left,
            position: 0,
        },
    );
    assert_eq!(
        state
            .panel(Side::Left)
            .active_tab()
            .filter
            .quick_filter
            .query(),
        "changed"
    );
    assert_eq!(state.active_tab().filter.quick_filter.query(), "updated");
}
