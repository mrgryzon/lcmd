use super::listing::cursor_after_vanish;
use super::*;
use crate::{Attrs, EntryKind, MarkConditionsConfig, MarkKind, Tri};
use std::ffi::OsString;

/// `Msg` travels through channels (`SendError<Msg>` is an `Err` type, and
/// clippy rejects one over 128 bytes, which `PathBuf` makes easy to reach
/// on Windows): box large payloads instead of growing it.
#[test]
fn a_message_stays_small() {
    assert!(
        std::mem::size_of::<Msg>() < 128,
        "{}",
        std::mem::size_of::<Msg>()
    );
}

#[test]
fn uris_without_a_host_go_up_to_their_root() {
    let remote = |uri: &str| Location::Remote { uri: uri.into() };
    assert_eq!(
        parent_location(&remote("admin:///root/a%20b")),
        Some(remote("admin:///root"))
    );
    assert_eq!(
        parent_location(&remote("admin:///root")),
        Some(remote("admin:///"))
    );
    assert_eq!(parent_location(&remote("admin:///")), None);
    assert_eq!(
        parent_location(&remote("sftp://host/home")),
        Some(remote("sftp://host"))
    );
    assert_eq!(parent_location(&remote("sftp://host/")), None);
}

fn entry(name: &str) -> Entry {
    Entry {
        name: OsString::from(name),
        location: Location::local(format!("/work/{name}")),
        kind: EntryKind::Dir,
        size: None,
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: crate::Properties::default(),
    }
}

fn archive_root(path: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(path)),
        inner: crate::location::ArchivePath(std::path::PathBuf::new()),
    }
}

/// Navigates the active tab to `location` and returns the generation loading.
fn open(state: &mut AppState, location: Location) -> u64 {
    let (effects, _) = reduce(state, Msg::Navigate(location));
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::LoadListing { r#gen, .. } => Some(*r#gen),
            _ => None,
        })
        .unwrap()
}

fn needs_password(state: &AppState, r#gen: u64, wrong: bool) -> Msg {
    Msg::ListingNeedsPassword {
        side: state.active,
        tab_id: state.active_tab().id,
        r#gen,
        archive: Location::local("/work/secret.7z"),
        wrong,
        message: "needs a password".into(),
    }
}

fn answered(state: &AppState, r#gen: u64, unlocked: bool) -> Msg {
    Msg::ArchivePasswordAnswered {
        side: state.active,
        tab_id: state.active_tab().id,
        r#gen,
        unlocked,
    }
}

#[test]
fn a_listing_that_needs_a_password_fails_and_asks_for_it() {
    for wrong in [false, true] {
        let mut state = AppState::default();
        let archive = archive_root("/work/secret.7z");
        let r#gen = open(&mut state, archive.clone());
        // A stale generation changes nothing.
        let (effects, change) = {
            let message = needs_password(&state, r#gen + 1, wrong);
            reduce(&mut state, message)
        };
        assert!(effects.is_empty() && change.is_none());
        let (effects, change) = {
            let message = needs_password(&state, r#gen, wrong);
            reduce(&mut state, message)
        };
        assert_eq!(
            effects,
            [Effect::AskArchivePassword {
                side: state.active,
                tab_id: state.active_tab().id,
                r#gen,
                archive: Location::local("/work/secret.7z"),
                wrong,
            }]
        );
        assert!(matches!(change, Some(StateChange::ListingChanged { .. })));
        assert!(matches!(
            &state.active_tab().load,
            LoadState::Failed { r#gen: failed, message, .. } if *failed == r#gen && message == "needs a password"
        ));
        assert_eq!(state.active_tab().location, archive);
    }
}

#[test]
fn an_unlocked_archive_is_listed_again_without_a_history_entry() {
    let mut state = AppState::default();
    let start = state.active_tab().location.clone();
    let archive = archive_root("/work/secret.7z");
    let r#gen = open(&mut state, archive.clone());
    {
        let message = needs_password(&state, r#gen, false);
        reduce(&mut state, message)
    };
    let history = format!("{:?}", state.active_tab().history);
    let (effects, _) = {
        let message = answered(&state, r#gen, true);
        reduce(&mut state, message)
    };
    assert!(matches!(
        effects.as_slice(),
        [Effect::LoadListing { location, r#gen: next, .. }] if *location == archive && *next > r#gen
    ));
    assert_eq!(state.active_tab().location, archive);
    assert_eq!(format!("{:?}", state.active_tab().history), history);
    // The answer counts once: a second one (for the old listing) is ignored.
    let (effects, change) = {
        let message = answered(&state, r#gen, false);
        reduce(&mut state, message)
    };
    assert!(effects.is_empty() && change.is_none());
    assert_eq!(state.active_tab().location, archive);
    assert_ne!(archive, start);
}

#[test]
fn a_cancelled_password_goes_back_to_where_the_panel_was() {
    let mut state = AppState::default();
    let start = Location::local("/work");
    open(&mut state, start.clone());
    let r#gen = open(&mut state, archive_root("/work/secret.7z"));
    {
        let message = needs_password(&state, r#gen, true);
        reduce(&mut state, message)
    };
    let (effects, _) = {
        let message = answered(&state, r#gen, false);
        reduce(&mut state, message)
    };
    assert!(matches!(
        effects.as_slice(),
        [Effect::LoadListing { location, .. }] if *location == start
    ));
    assert_eq!(state.active_tab().location, start);
}

#[test]
fn a_cancelled_password_without_history_shows_the_archive_folder() {
    let mut state = AppState::default();
    let archive = Location::Archive {
        container: Box::new(archive_root("/data/outer.zip")),
        inner: crate::location::ArchivePath("inner.7z".into()),
    };
    state.panel_mut(state.active).active_tab_mut().location = archive.clone();
    let r#gen = open(&mut state, archive);
    state.panel_mut(state.active).active_tab_mut().history = crate::state::NavHistory::default();
    {
        let message = needs_password(&state, r#gen, false);
        reduce(&mut state, message)
    };
    {
        let message = answered(&state, r#gen, false);
        reduce(&mut state, message)
    };
    let tab = state.active_tab();
    assert_eq!(tab.location, Location::local("/data"));
    assert_eq!(
        tab.cursor.as_ref().map(|key| key.location.clone()),
        Some(Location::local("/data/outer.zip"))
    );
}

/// A panel that listed `/work` (with one entry) and navigated to the archive.
fn opened_from_a_listed_folder(state: &mut AppState) -> (Location, u64, String) {
    let start = Location::local("/work");
    let first = open(state, start.clone());
    let side = state.active;
    let tab_id = state.active_tab().id;
    reduce(
        state,
        Msg::ListingChunk {
            side,
            tab_id,
            r#gen: first,
            entries: vec![entry("docs")],
        },
    );
    reduce(
        state,
        Msg::ListingDone {
            side,
            tab_id,
            r#gen: first,
        },
    );
    let history = format!("{:?}", state.active_tab().history);
    let r#gen = open(state, archive_root("/work/secret.7z"));
    (start, r#gen, history)
}

#[test]
fn a_password_prompt_keeps_the_previous_listing_and_location() {
    let mut state = AppState::default();
    let (start, r#gen, history) = opened_from_a_listed_folder(&mut state);
    let message = needs_password(&state, r#gen, false);
    let (effects, _) = reduce(&mut state, message);
    assert!(matches!(
        effects.as_slice(),
        [Effect::AskArchivePassword { .. }]
    ));
    let tab = state.active_tab();
    assert_eq!(tab.location, start);
    assert!(matches!(tab.load, LoadState::Loaded { .. }));
    assert_eq!(tab.listing.entries.len(), 1);
    assert_eq!(tab.listing.location, start);
    assert_eq!(format!("{:?}", tab.history), history);
    assert!(tab.password_pending.is_some());
}

#[test]
fn a_cancelled_prompt_leaves_the_panel_and_history_alone() {
    let mut state = AppState::default();
    let (start, r#gen, before) = opened_from_a_listed_folder(&mut state);
    let message = needs_password(&state, r#gen, false);
    reduce(&mut state, message);
    let (effects, _) = {
        let message = answered(&state, r#gen, false);
        reduce(&mut state, message)
    };
    let tab = state.active_tab();
    assert_eq!(tab.location, start);
    assert!(tab.password_pending.is_none());
    assert!(!matches!(tab.load, LoadState::Failed { .. }));
    assert_eq!(format!("{:?}", tab.history), before);
    assert!(matches!(
        effects.as_slice(),
        [Effect::LoadListing { location, .. }] if *location == start
    ));
}

#[test]
fn an_unlocked_prompt_enters_the_archive_with_the_history_entry() {
    let mut state = AppState::default();
    let (start, r#gen, _) = opened_from_a_listed_folder(&mut state);
    let archive = archive_root("/work/secret.7z");
    let message = needs_password(&state, r#gen, false);
    reduce(&mut state, message);
    let (effects, _) = {
        let message = answered(&state, r#gen, true);
        reduce(&mut state, message)
    };
    assert!(matches!(
        effects.as_slice(),
        [Effect::LoadListing { location, .. }] if *location == archive
    ));
    let tab = state.active_tab();
    assert_eq!(tab.location, archive);
    let mut history = tab.history.clone();
    assert_eq!(
        history
            .back(&archive, crate::state::ViewPos::default())
            .map(|entry| entry.0),
        Some(start)
    );
}

#[test]
fn a_wrong_password_asks_again_and_cancel_still_goes_back() {
    let mut state = AppState::default();
    let (start, r#gen, before) = opened_from_a_listed_folder(&mut state);
    let message = needs_password(&state, r#gen, false);
    reduce(&mut state, message);
    let (effects, _) = {
        let message = answered(&state, r#gen, true);
        reduce(&mut state, message)
    };
    let next = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::LoadListing { r#gen, .. } => Some(*r#gen),
            _ => None,
        })
        .unwrap();
    let (effects, _) = {
        let message = needs_password(&state, next, true);
        reduce(&mut state, message)
    };
    assert!(matches!(
        effects.as_slice(),
        [Effect::AskArchivePassword { wrong: true, .. }]
    ));
    assert_eq!(state.active_tab().location, start);
    assert_eq!(state.active_tab().listing.entries.len(), 1);
    {
        let message = answered(&state, next, false);
        reduce(&mut state, message)
    };
    assert_eq!(state.active_tab().location, start);
    assert_eq!(format!("{:?}", state.active_tab().history), before);
}

#[test]
fn a_password_answer_for_another_tab_or_listing_is_ignored() {
    let mut state = AppState::default();
    let archive = archive_root("/work/secret.7z");
    let r#gen = open(&mut state, archive.clone());
    {
        let message = needs_password(&state, r#gen, false);
        reduce(&mut state, message)
    };
    let old_answer = answered(&state, r#gen, true);
    let elsewhere = Location::local("/elsewhere");
    open(&mut state, elsewhere.clone());
    let (effects, change) = reduce(&mut state, old_answer);
    assert!(effects.is_empty() && change.is_none());
    assert_eq!(state.active_tab().location, elsewhere);
}

#[test]
fn usage_directories_have_a_parent_but_the_scanned_root_has_none() {
    use crate::disk_usage::{UsageId, UsagePath, usage_location};
    let at = |segments: &[&str]| {
        usage_location(&UsagePath {
            id: UsageId(3),
            segments: segments.iter().map(OsString::from).collect(),
        })
    };
    assert_eq!(parent_location(&at(&["a", "b"])), Some(at(&["a"])));
    assert_eq!(parent_location(&at(&["a"])), Some(at(&[])));
    assert_eq!(parent_location(&at(&[])), None);
    assert_eq!(
        parent_location(&Location::Virtual {
            id: "search:1".to_owned()
        }),
        None
    );
}

#[test]
fn panel_display_messages_only_update_the_requested_active_tab() {
    for side in [Side::Left, Side::Right] {
        let mut state = AppState {
            active: side.other(),
            ..AppState::default()
        };
        let untouched = state.active_tab().clone();
        let hidden = state.panel(side).active_tab().filter.show_hidden;
        let (_, change) = reduce(&mut state, Msg::TogglePanelHidden(side));
        assert!(
            matches!(change, Some(StateChange::ListingChanged { side: changed, .. }) if changed == side)
        );
        assert_eq!(state.panel(side).active_tab().filter.show_hidden, !hidden);
        let sort = SortSpec {
            key: crate::SortKey::Size,
            ascending: false,
            ..SortSpec::default()
        };
        let (_, change) = reduce(
            &mut state,
            Msg::SetPanelSort {
                side,
                sort: sort.clone(),
            },
        );
        assert!(
            matches!(change, Some(StateChange::SortChanged { side: changed, .. }) if changed == side)
        );
        assert_eq!(state.panel(side).active_tab().sort, sort);
        reduce(
            &mut state,
            Msg::SetPanelViewMode {
                side,
                mode: "brief".into(),
            },
        );
        assert_eq!(state.panel(side).active_tab().view_mode, "brief");
        assert_eq!(state.active, side.other());
        assert_eq!(state.active_tab().view_mode, untouched.view_mode);
        assert_eq!(state.active_tab().sort, untouched.sort);
        assert_eq!(
            state.active_tab().filter.show_hidden,
            untouched.filter.show_hidden
        );
    }
}

#[test]
fn set_marks_replaces_the_marks_of_one_panel_with_listed_entries() {
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![entry("a.txt"), entry("b.txt"), entry("c.md")],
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
    update(&mut state, Msg::ToggleMarkEntry(entry("a.txt").key()));
    let (_, change) = reduce(
        &mut state,
        Msg::SetMarks {
            side: Side::Left,
            keys: vec![
                entry("b.txt").key(),
                entry("c.md").key(),
                entry("gone").key(),
            ],
        },
    );
    assert!(matches!(
        change,
        Some(StateChange::MarksChanged {
            side: Side::Left,
            ..
        })
    ));
    let marks = &state.panel(Side::Left).active_tab().marks;
    assert!(!marks.contains(&entry("a.txt").key()), "old marks go");
    assert!(marks.contains(&entry("b.txt").key()));
    assert!(marks.contains(&entry("c.md").key()));
    assert_eq!(marks.len(), 2, "unlisted keys are ignored");
    update(
        &mut state,
        Msg::SetMarks {
            side: Side::Left,
            keys: Vec::new(),
        },
    );
    assert!(state.panel(Side::Left).active_tab().marks.is_empty());
}

#[test]
fn toggle_marks_changes_the_listed_entries_of_one_panel_at_once() {
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    load_listing(&mut state, 1, &["a", "b", "c"]);
    update(&mut state, Msg::ToggleMarkEntry(entry("a").key()));
    let (_, change) = reduce(
        &mut state,
        Msg::ToggleMarks {
            side: Side::Left,
            keys: vec![entry("a").key(), entry("b").key(), entry("gone").key()],
        },
    );
    assert!(matches!(
        change,
        Some(StateChange::MarksChanged {
            side: Side::Left,
            ..
        })
    ));
    let marks = &state.panel(Side::Left).active_tab().marks;
    assert!(marks.contains(&entry("b").key()));
    assert_eq!(marks.len(), 1, "a is unmarked, an unlisted key is ignored");
}

#[test]
fn masks_ranges_filters_and_removals_preserve_selection() {
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    let mut hidden = entry(".hidden");
    hidden.attrs.hidden = true;
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![entry("a.txt"), entry("b.txt"), entry("c.md"), hidden],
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
    update(&mut state, Msg::SetCursor(Some(entry("a.txt").key())));
    update(&mut state, Msg::MarkRange(entry("b.txt").key()));
    assert_eq!(state.active_tab().marks.len(), 2);
    update(
        &mut state,
        Msg::MarkMask {
            mask: Mask::parse("*.txt").unwrap(),
            marked: false,
        },
    );
    assert!(state.active_tab().marks.is_empty());
    update(&mut state, Msg::ToggleHidden);
    update(&mut state, Msg::InvertMarks);
    assert_eq!(state.active_tab().marks.len(), 3);
    update(&mut state, Msg::SetFilter(Mask::parse("*.md").unwrap()));
    assert_eq!(state.active_tab().visible_entries().count(), 1);
    assert_eq!(state.active_tab().cursor.as_ref().unwrap().name, "c.md");
    update(&mut state, Msg::SetFilter(Mask::default()));
    update(&mut state, Msg::QuickSearch("B.T".into()));
    assert_eq!(state.active_tab().cursor.as_ref().unwrap().name, "b.txt");
    update(
        &mut state,
        Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            removed: vec![entry("b.txt").key()],
            upserted: vec![],
        },
    );
    assert!(!state.active_tab().marks.contains(&entry("b.txt").key()));
    assert_eq!(state.active_tab().marks.len(), 2);
}

#[test]
fn the_typed_jump_text_is_forgotten_when_the_folder_changes() {
    let mut state = AppState::new(Location::local("/a"), Location::local("/b"));
    update(&mut state, Msg::QuickSearch("do".into()));
    // Reading the same folder again keeps it.
    update(&mut state, Msg::Navigate(Location::local("/a")));
    assert_eq!(state.active_tab().filter.quick_search, "do");
    update(&mut state, Msg::Navigate(Location::local("/a/docs")));
    assert_eq!(state.active_tab().filter.quick_search, "");
}

#[test]
fn set_marks_replaces_the_marks_with_listed_entries() {
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![entry("a"), entry("b"), entry("c")],
        },
    );
    update(&mut state, Msg::ToggleMarkEntry(entry("a").key()));
    update(
        &mut state,
        Msg::SetMarks {
            side: Side::Left,
            keys: vec![entry("b").key(), entry("c").key(), entry("gone").key()],
        },
    );
    let marks = &state.active_tab().marks;
    assert!(!marks.contains(&entry("a").key()));
    assert!(marks.contains(&entry("b").key()) && marks.contains(&entry("c").key()));
    assert_eq!(marks.len(), 2, "an entry that is not listed is not marked");
    update(
        &mut state,
        Msg::SetMarks {
            side: Side::Left,
            keys: Vec::new(),
        },
    );
    assert!(state.active_tab().marks.is_empty());
}

fn git_view(records: &[&str], prefix: &str) -> crate::git::GitView {
    let mut output = Vec::new();
    for record in records {
        output.extend_from_slice(record.as_bytes());
        output.push(0);
    }
    crate::git::GitView {
        status: Arc::new(crate::git::parse_status("/work".into(), &output)),
        prefix: prefix.into(),
    }
}

#[test]
fn git_view_is_kept_per_tab_and_dropped_when_navigating_away() {
    let mut state = AppState::default();
    let location = state.active_tab().location.clone();
    let tab_id = state.active_tab().id;
    let view = git_view(&["? new"], "");
    let message = |location: &Location, view: Option<crate::git::GitView>| Msg::SetGitView {
        side: Side::Left,
        tab_id,
        location: location.clone(),
        view,
    };
    update(&mut state, message(&location, Some(view.clone())));
    assert_eq!(state.active_tab().git, Some(view.clone()));

    // A refresh of the same location keeps it.
    update(&mut state, Msg::Refresh);
    assert_eq!(state.active_tab().git, Some(view.clone()));

    // An answer for a location the tab has left is ignored.
    let elsewhere = Location::local("/elsewhere");
    update(&mut state, message(&elsewhere, None));
    assert_eq!(state.active_tab().git, Some(view.clone()));

    // Navigating elsewhere forgets the status of the old folder.
    update(&mut state, Msg::Navigate(elsewhere.clone()));
    assert_eq!(state.active_tab().git, None);
    update(&mut state, message(&location, Some(view)));
    assert_eq!(state.active_tab().git, None, "stale answer");
}

fn comments(pairs: &[(&str, &str)]) -> Arc<crate::comments::FolderComments> {
    Arc::new(crate::comments::FolderComments::from_pairs(
        pairs
            .iter()
            .map(|(name, comment)| ((*name).to_owned(), (*comment).to_owned())),
    ))
}

#[test]
fn comments_are_kept_per_tab_merged_by_name_and_dropped_when_navigating_away() {
    let mut state = AppState::default();
    let location = state.active_tab().location.clone();
    let tab_id = state.active_tab().id;
    let message = |location: &Location,
                   found: Option<Arc<crate::comments::FolderComments>>,
                   covered: Option<Vec<String>>| Msg::SetComments {
        side: Side::Left,
        tab_id,
        location: location.clone(),
        comments: found,
        covered,
    };
    let first = comments(&[("a.txt", "about a"), ("b.txt", "about b")]);
    update(&mut state, message(&location, Some(first.clone()), None));
    assert_eq!(state.active_tab().comments, Some(first.clone()));

    // Read file by file: only the names read are replaced.
    update(
        &mut state,
        message(
            &location,
            Some(comments(&[("a.txt", "changed")])),
            Some(vec!["a.txt".to_owned(), "c.txt".to_owned()]),
        ),
    );
    let merged = state.active_tab().comments.clone().unwrap();
    assert_eq!(merged.get("a.txt"), Some("changed"));
    assert_eq!(merged.get("b.txt"), Some("about b"));

    // Nothing left: no comments at all.
    update(
        &mut state,
        message(
            &location,
            Some(comments(&[])),
            Some(vec!["a.txt".to_owned(), "b.txt".to_owned()]),
        ),
    );
    assert_eq!(state.active_tab().comments, None);

    // A refresh of the same location keeps them; an answer for another
    // location is ignored; navigating forgets them.
    update(&mut state, message(&location, Some(first.clone()), None));
    update(&mut state, Msg::Refresh);
    assert_eq!(state.active_tab().comments, Some(first.clone()));
    let elsewhere = Location::local("/elsewhere");
    update(&mut state, message(&elsewhere, None, None));
    assert_eq!(state.active_tab().comments, Some(first.clone()));
    update(&mut state, Msg::Navigate(elsewhere));
    assert_eq!(state.active_tab().comments, None);
    update(&mut state, message(&location, Some(first), None));
    assert_eq!(state.active_tab().comments, None, "stale answer");
}

#[test]
fn sorting_by_comment_puts_uncommented_entries_first_and_follows_the_comments() {
    let mut state = AppState::default();
    let location = state.active_tab().location.clone();
    let tab_id = state.active_tab().id;
    update(&mut state, Msg::Refresh);
    let generation = state.active_tab().listing.generation;
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id,
            r#gen: generation,
            entries: ["a", "b", "c", "d"]
                .into_iter()
                .map(|name| {
                    let mut file = entry(name);
                    file.kind = EntryKind::File;
                    file
                })
                .collect(),
        },
    );
    update(
        &mut state,
        Msg::SetSort(SortSpec {
            key: SortKey::Comment,
            ..SortSpec::default()
        }),
    );
    let names = |state: &AppState| -> Vec<String> {
        state
            .active_tab()
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(
        names(&state),
        ["a", "b", "c", "d"],
        "by name without comments"
    );
    update(
        &mut state,
        Msg::SetComments {
            side: Side::Left,
            tab_id,
            location,
            comments: Some(comments(&[
                ("b", "zebra"),
                ("d", "Apple\nsecond line"),
                ("a", "banana"),
            ])),
            covered: None,
        },
    );
    assert_eq!(
        names(&state),
        ["c", "d", "a", "b"],
        "none first, then by text"
    );
    update(
        &mut state,
        Msg::SetSort(SortSpec {
            key: SortKey::Comment,
            ascending: false,
            ..SortSpec::default()
        }),
    );
    assert_eq!(names(&state), ["b", "a", "d", "c"]);
}

#[test]
fn descript_ion_counts_as_hidden() {
    let mut state = AppState::default();
    let tab_id = state.active_tab().id;
    update(&mut state, Msg::Refresh);
    let generation = state.active_tab().listing.generation;
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id,
            r#gen: generation,
            entries: ["a", "descript.ion", "DESCRIPT.ION"]
                .into_iter()
                .map(|name| {
                    let mut file = entry(name);
                    file.kind = EntryKind::File;
                    file
                })
                .collect(),
        },
    );
    let visible = |state: &AppState| state.active_tab().visible_entries().count();
    assert_eq!(visible(&state), 3, "shown with hidden files");
    update(&mut state, Msg::ToggleHidden);
    assert_eq!(visible(&state), 1);
}

#[test]
fn sorting_by_git_puts_changed_entries_first_and_follows_the_view() {
    let mut state = AppState::default();
    let location = state.active_tab().location.clone();
    let tab_id = state.active_tab().id;
    update(&mut state, Msg::Refresh);
    let generation = state.active_tab().listing.generation;
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id,
            r#gen: generation,
            entries: ["a-clean", "b-untracked", "c-modified", "d-ignored"]
                .into_iter()
                .map(|name| {
                    let mut file = entry(name);
                    file.kind = EntryKind::File;
                    file
                })
                .collect(),
        },
    );
    update(
        &mut state,
        Msg::SetSort(SortSpec {
            key: SortKey::Git,
            ..SortSpec::default()
        }),
    );
    let names = |state: &AppState| -> Vec<String> {
        state
            .active_tab()
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(
        names(&state),
        ["a-clean", "b-untracked", "c-modified", "d-ignored"],
        "without a status the order is by name"
    );
    let view = git_view(
        &[
            "1 .M N... 100644 100644 100644 1111111111111111111111111111111111111111 1111111111111111111111111111111111111111 c-modified",
            "? b-untracked",
            "! d-ignored",
        ],
        "",
    );
    update(
        &mut state,
        Msg::SetGitView {
            side: Side::Left,
            tab_id,
            location,
            view: Some(view),
        },
    );
    assert_eq!(
        names(&state),
        ["c-modified", "b-untracked", "d-ignored", "a-clean"],
        "modified, untracked, ignored, clean"
    );
    update(
        &mut state,
        Msg::SetSort(SortSpec {
            key: SortKey::Git,
            ascending: false,
            ..SortSpec::default()
        }),
    );
    assert_eq!(
        names(&state),
        ["a-clean", "d-ignored", "b-untracked", "c-modified"]
    );
}

#[test]
fn duplicate_results_keep_their_group_order_whatever_the_sort() {
    let result = |name: &str, group: u64| {
        let mut file = entry(name);
        file.location = Location::local(format!("/data/{name}"));
        file.extra = crate::Properties::new([(
            crate::PropertyKey::from_static(crate::duplicates::keys::GROUP),
            crate::PropertyValue::UInt(group),
        )]);
        Arc::new(file)
    };
    let mut entries = vec![result("a", 2), result("z", 1), result("m", 1)];
    let location = Location::Virtual {
        id: "duplicates-1".into(),
    };
    let columns = crate::CustomColumns::default();
    sort_listing(
        &SortSpec {
            ascending: false,
            ..SortSpec::default()
        },
        &location,
        &mut entries,
        &columns,
        None,
        None,
        &crate::owner::AccountNames::new(),
    );
    let names: Vec<_> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["m", "z", "a"], "by group, then path, not by name");
}

#[test]
fn sort_is_per_panel_and_preserves_cursor() {
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    let mut a = entry("a");
    let mut b = entry("b");
    a.size = Some(5);
    b.size = Some(1);
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![a.clone(), b.clone()],
        },
    );
    update(&mut state, Msg::SetCursor(Some(a.key())));
    let spec = SortSpec {
        key: crate::SortKey::Size,
        ..SortSpec::default()
    };
    update(&mut state, Msg::SetSort(spec.clone()));
    assert_eq!(state.active_tab().listing.entries[0].name, "b");
    assert_eq!(state.active_tab().cursor, Some(a.key()));
    update(&mut state, Msg::SwitchActive);
    assert_ne!(state.active_tab().sort, spec);
}

#[test]
fn navigation_emits_listing_effect_and_parent_restores_cursor() {
    let mut state = AppState::new(Location::local("/work"), Location::local("/"));
    let effects = update(&mut state, Msg::Navigate(Location::local("/work/sub")));
    assert_eq!(
        effects,
        [Effect::LoadListing {
            side: Side::Left,
            tab_id: 0,
            location: Location::local("/work/sub"),
            r#gen: 1
        }]
    );
    update(&mut state, Msg::GoParent);
    assert_eq!(state.active_tab().location, Location::local("/work"));
    assert_eq!(
        state.active_tab().cursor,
        Some(EntryKey {
            location: Location::local("/work/sub"),
            name: OsString::from("sub")
        })
    );
}

#[test]
fn history_back_to_an_ancestor_restores_cursor_on_the_directory_left() {
    let key = |path: &str, name: &str| EntryKey {
        location: Location::local(path),
        name: OsString::from(name),
    };
    let mut state = AppState::new(Location::local("/work"), Location::local("/"));
    update(&mut state, Msg::Navigate(Location::local("/work/sub")));
    update(&mut state, Msg::HistoryBack);
    assert_eq!(state.active_tab().location, Location::local("/work"));
    assert_eq!(state.active_tab().cursor, Some(key("/work/sub", "sub")));
    // Forward into a descendant (or to an unrelated place) starts at the top.
    update(&mut state, Msg::HistoryForward);
    assert_eq!(state.active_tab().cursor, None);

    update(&mut state, Msg::Navigate(Location::local("/work/sub/deep")));
    update(
        &mut state,
        Msg::HistoryJump {
            backwards: true,
            steps: 2,
        },
    );
    assert_eq!(state.active_tab().location, Location::local("/work"));
    assert_eq!(state.active_tab().cursor, Some(key("/work/sub", "sub")));

    update(&mut state, Msg::Navigate(Location::local("/other")));
    update(&mut state, Msg::HistoryBack);
    assert_eq!(state.active_tab().location, Location::local("/work"));
    assert_eq!(state.active_tab().cursor, None);
}

#[test]
fn history_back_out_of_an_archive_selects_the_archive_file() {
    use crate::location::ArchivePath;
    let container = Location::local("/work/outer.zip");
    let mut state = AppState::new(Location::local("/work"), Location::local("/"));
    update(
        &mut state,
        Msg::Navigate(Location::Archive {
            container: Box::new(container.clone()),
            inner: ArchivePath("folder".into()),
        }),
    );
    update(&mut state, Msg::HistoryBack);
    assert_eq!(
        state.active_tab().cursor,
        Some(EntryKey {
            location: container,
            name: OsString::from("outer.zip"),
        })
    );
}

#[test]
fn archive_parent_restores_container_cursor_including_nested_archives() {
    use crate::location::ArchivePath;
    let outer = Location::local("/work/outer.zip");
    let nested = Location::Archive {
        container: Box::new(outer.clone()),
        inner: ArchivePath("folder/inner.tar".into()),
    };
    for container in [outer.clone(), nested.clone()] {
        let root = Location::Archive {
            container: Box::new(container.clone()),
            inner: ArchivePath(std::path::PathBuf::new()),
        };
        let mut state = AppState::new(root, Location::local("/"));
        update(&mut state, Msg::GoParent);
        assert_eq!(
            state.active_tab().location,
            parent_location(&container).unwrap()
        );
        assert_eq!(
            state.active_tab().cursor,
            Some(EntryKey {
                location: container.clone(),
                name: location_name(&container).unwrap(),
            })
        );
    }
}

#[test]
fn leaving_an_archive_entered_from_a_virtual_view_returns_to_it() {
    use crate::location::ArchivePath;
    let view = Location::Virtual {
        id: "usage:1".into(),
    };
    let zip = Location::local("/work/a.zip");
    let at = |inner: &str| Location::Archive {
        container: Box::new(zip.clone()),
        inner: ArchivePath(inner.into()),
    };
    let mut state = AppState::new(view.clone(), Location::local("/"));
    update(&mut state, Msg::Navigate(at("")));
    update(&mut state, Msg::Navigate(at("docs")));
    // Up inside the archive works as before ...
    update(&mut state, Msg::GoParent);
    assert_eq!(state.active_tab().location, at(""));
    // ... the archive root leads back to the view, the cursor on the archive.
    update(&mut state, Msg::GoParent);
    assert_eq!(state.active_tab().location, view);
    assert_eq!(
        state.active_tab().cursor,
        Some(EntryKey {
            location: zip.clone(),
            name: OsString::from("a.zip"),
        })
    );
    assert!(state.active_tab().archive_return.is_none());
    // Back returns into the archive.
    update(&mut state, Msg::HistoryBack);
    assert_eq!(state.active_tab().location, at(""));
}

#[test]
fn leaving_an_archive_entered_from_a_folder_goes_to_its_folder() {
    use crate::location::ArchivePath;
    let zip = Location::local("/work/a.zip");
    let root = Location::Archive {
        container: Box::new(zip),
        inner: ArchivePath(std::path::PathBuf::new()),
    };
    let mut state = AppState::new(Location::local("/work"), Location::local("/"));
    update(&mut state, Msg::Navigate(root));
    assert!(state.active_tab().archive_return.is_none());
    update(&mut state, Msg::GoParent);
    assert_eq!(state.active_tab().location, Location::local("/work"));
}

#[test]
fn old_or_completed_listing_generations_are_ignored() {
    let mut state = AppState::new(Location::local("/a"), Location::local("/"));
    update(&mut state, Msg::Navigate(Location::local("/b")));
    update(&mut state, Msg::Navigate(Location::local("/c")));
    assert_eq!(
        update(
            &mut state,
            Msg::ListingChunk {
                side: Side::Left,
                tab_id: 0,
                r#gen: 1,
                entries: vec![entry("stale")]
            }
        ),
        Vec::new()
    );
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 2,
            entries: vec![entry("current")],
        },
    );
    update(
        &mut state,
        Msg::ListingDone {
            side: Side::Left,
            tab_id: 0,
            r#gen: 2,
        },
    );
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 2,
            entries: vec![entry("late")],
        },
    );
    assert_eq!(state.active_tab().listing.entries.len(), 1);
    assert_eq!(state.active_tab().listing.entries[0].name, "current");
}

#[test]
fn listing_results_are_applied_to_their_panel_after_focus_changes() {
    let mut state = AppState::default();
    update(&mut state, Msg::Navigate(Location::local("/left")));
    update(&mut state, Msg::SwitchActive);
    update(&mut state, Msg::Navigate(Location::local("/right")));
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![entry("left-result")],
        },
    );
    assert_eq!(
        state.panel(Side::Left).active_tab().listing.entries[0].name,
        "left-result"
    );
    assert_eq!(
        state.panel(Side::Right).active_tab().listing.entries.len(),
        0
    );
}

#[test]
fn explicit_cursor_selection_rejects_stale_entries_and_keeps_marks() {
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![entry("a"), entry("b")],
        },
    );
    let a = entry("a").key();
    let b = entry("b").key();
    update(&mut state, Msg::SetCursor(Some(a.clone())));
    update(&mut state, Msg::ToggleMark);
    update(&mut state, Msg::SetCursor(Some(b.clone())));
    assert_eq!(state.active_tab().cursor, Some(b.clone()));
    assert!(state.active_tab().marks.contains(&a));
    update(&mut state, Msg::SetCursor(Some(entry("missing").key())));
    assert_eq!(state.active_tab().cursor, Some(b));
    update(&mut state, Msg::SetCursor(None));
    assert_eq!(state.active_tab().cursor, None);
    assert!(state.active_tab().marks.contains(&a));
}

#[test]
fn switch_cursor_marks_and_sort_are_table_driven() {
    let cases = [
        (Msg::MoveCursor(1), Some("a")),
        (Msg::MoveCursor(1), Some("b")),
        (Msg::MoveCursor(1), Some("b")),
        (Msg::MoveCursor(-1), Some("a")),
    ];
    let mut state = AppState::new(Location::local("/"), Location::local("/other"));
    update(&mut state, Msg::Navigate(Location::local("/listing")));
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![entry("b"), entry("a")],
        },
    );
    for (message, expected) in cases {
        update(&mut state, message);
        let actual = state
            .active_tab()
            .cursor
            .as_ref()
            .map(|key| key.name.to_string_lossy().into_owned());
        assert_eq!(actual.as_deref(), expected);
    }
    update(&mut state, Msg::ToggleMark);
    assert_eq!(state.active_tab().marks.len(), 1);
    let descending = SortSpec {
        ascending: false,
        ..SortSpec::default()
    };
    update(&mut state, Msg::SetSort(descending));
    assert_eq!(state.active_tab().listing.entries[0].name, "b");
    update(&mut state, Msg::SwitchActive);
    assert_eq!(state.active, Side::Right);
    assert_eq!(state.active_tab().location, Location::local("/other"));
}

#[test]
fn store_notifies_subscribers_of_changes() {
    let mut store = Store::new(AppState::default());
    let events = store.subscribe();
    store.dispatch(Msg::SwitchActive);
    assert_eq!(
        events.recv().unwrap(),
        StateChange::ActivePanelChanged {
            active: Side::Right
        }
    );
}

#[test]
fn reducer_history_truncates_forward_and_jump_navigates() {
    let mut state = AppState::new(Location::local("/a"), Location::local("/"));
    state.active_tab_mut().history = crate::NavHistory::with_limit(2);
    for path in ["/b", "/c", "/d"] {
        update(&mut state, Msg::Navigate(Location::local(path)));
    }
    update(
        &mut state,
        Msg::HistoryJump {
            backwards: true,
            steps: 2,
        },
    );
    assert_eq!(state.active_tab().location, Location::local("/b"));
    update(&mut state, Msg::HistoryBack);
    assert_eq!(state.active_tab().location, Location::local("/b"));
    update(&mut state, Msg::HistoryForward);
    assert_eq!(state.active_tab().location, Location::local("/c"));
    update(&mut state, Msg::Navigate(Location::local("/new")));
    update(&mut state, Msg::HistoryForward);
    assert_eq!(state.active_tab().location, Location::local("/new"));
}

#[test]
fn tab_open_close_reopen_preserves_indices_and_prevents_closing_last_tab() {
    let mut state = AppState::new(Location::local("/left"), Location::local("/right"));
    update(&mut state, Msg::OpenTabAt(Location::local("/second")));
    update(&mut state, Msg::OpenTabAt(Location::local("/third")));
    assert_eq!(state.panel(Side::Left).active_tab, 2);

    update(
        &mut state,
        Msg::CloseTab {
            side: Side::Left,
            tab_id: 3,
        },
    );
    assert_eq!(state.panel(Side::Left).active_tab, 1);
    assert_eq!(
        state.panel(Side::Left).active_tab().location,
        Location::local("/second")
    );
    update(
        &mut state,
        Msg::CloseTab {
            side: Side::Left,
            tab_id: 0,
        },
    );
    assert_eq!(state.panel(Side::Left).active_tab, 0);

    update(&mut state, Msg::ReopenClosedTab);
    assert_eq!(state.panel(Side::Left).active_tab, 1);
    assert_eq!(
        state.panel(Side::Left).active_tab().location,
        Location::local("/left")
    );
    let remaining_id = state.panel(Side::Left).active_tab().id;
    update(
        &mut state,
        Msg::CloseTab {
            side: Side::Left,
            tab_id: remaining_id,
        },
    );
    assert_eq!(state.panel(Side::Left).tabs.len(), 1);
    let last_left_tab = state.panel(Side::Left).tabs[0].id;
    update(
        &mut state,
        Msg::CloseTab {
            side: Side::Left,
            tab_id: last_left_tab,
        },
    );
    assert_eq!(state.panel(Side::Left).tabs.len(), 1);
}

#[test]
fn a_panel_remembers_a_limited_number_of_closed_tabs() {
    let mut state = AppState::default();
    let side = state.active;
    let limit = super::navigate::MAX_CLOSED_TABS;
    for count in 0..limit + 5 {
        let place = Location::local(format!("/{count}"));
        update(&mut state, Msg::OpenTabAt(place));
        let tab_id = state.active_tab().id;
        update(&mut state, Msg::CloseTab { side, tab_id });
    }
    let closed = &state.panel(side).closed_tabs;
    assert_eq!(closed.len(), limit);
    assert_eq!(closed[0].location, Location::local("/5"), "oldest go first");
}

#[test]
fn set_view_mode_miller_applies_to_the_active_tab_only() {
    let mut state = AppState::new(Location::local("/left"), Location::local("/right"));
    update(&mut state, Msg::SetViewMode("miller".into()));
    assert_eq!(state.panel(Side::Left).active_tab().view_mode, "miller");
    assert_ne!(state.panel(Side::Right).active_tab().view_mode, "miller");
    update(&mut state, Msg::SetViewMode("full".into()));
    assert_eq!(state.panel(Side::Left).active_tab().view_mode, "full");
}

#[test]
fn opening_a_duplicate_tab_copies_settings_history_and_marks_independently() {
    let mut state = AppState::new(Location::local("/same"), Location::local("/right"));
    let marked = EntryKey {
        location: Location::local("/same/item"),
        name: "item".into(),
    };
    state.active_tab_mut().sort.key = crate::SortKey::Size;
    state.active_tab_mut().view_mode = "brief".into();
    state
        .active_tab_mut()
        .history
        .push(Location::local("/parent"), crate::state::ViewPos::default());
    state.active_tab_mut().marks.set(marked.clone(), true);

    update(&mut state, Msg::OpenTab);

    let duplicate = state.active_tab();
    assert_eq!(duplicate.location, Location::local("/same"));
    assert_eq!(duplicate.sort.key, crate::SortKey::Size);
    assert_eq!(duplicate.view_mode, "brief");
    assert!(duplicate.history.can_go_back());
    assert!(duplicate.marks.contains(&marked));
    state.active_tab_mut().marks.clear();
    assert!(state.panel(Side::Left).tabs[0].marks.contains(&marked));
}

#[test]
fn tabs_reorder_and_move_between_panels_without_emptying_a_panel() {
    let mut state = AppState::new(Location::local("/a"), Location::local("/b"));
    update(&mut state, Msg::OpenTabAt(Location::local("/c")));
    update(
        &mut state,
        Msg::MoveTab {
            from: Side::Left,
            to: Side::Left,
            tab_id: 2,
            position: 0,
        },
    );
    assert_eq!(
        state.panel(Side::Left).tabs[0].location,
        Location::local("/c")
    );
    assert_eq!(state.panel(Side::Left).active_tab().id, 2);

    update(
        &mut state,
        Msg::MoveTab {
            from: Side::Left,
            to: Side::Right,
            tab_id: 2,
            position: 1,
        },
    );
    assert_eq!(state.panel(Side::Left).tabs.len(), 1);
    assert_eq!(
        state.panel(Side::Left).active_tab().location,
        Location::local("/a")
    );
    assert_eq!(state.panel(Side::Right).tabs.len(), 2);
    assert_eq!(
        state.panel(Side::Right).tabs[1].location,
        Location::local("/c")
    );
    assert_eq!(state.panel(Side::Right).active_tab, 1);
    assert_ne!(
        state.panel(Side::Left).tabs[0].id,
        state.panel(Side::Right).tabs[0].id
    );
    assert_ne!(
        state.panel(Side::Left).tabs[0].id,
        state.panel(Side::Right).tabs[1].id
    );
}

/// The tab that stays in place of a panel's last one, moved away, shows hidden
/// files like the one it replaces.
#[test]
fn the_replacement_of_a_moved_tab_keeps_its_hidden_files_setting() {
    for shown in [true, false] {
        let mut state = AppState::new(Location::local("/a"), Location::local("/b"));
        state.active_tab_mut().filter.show_hidden = shown;
        update(
            &mut state,
            Msg::MoveTab {
                from: Side::Left,
                to: Side::Right,
                tab_id: 0,
                position: 1,
            },
        );
        assert_eq!(state.panel(Side::Left).tabs[0].filter.show_hidden, shown);
    }
}

/// Load `names` into the left tab and finish loading generation `generation`.
fn load_listing(state: &mut AppState, generation: u64, names: &[&str]) {
    update(
        state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: generation,
            entries: names.iter().map(|name| entry(name)).collect(),
        },
    );
    update(
        state,
        Msg::ListingDone {
            side: Side::Left,
            tab_id: 0,
            r#gen: generation,
        },
    );
}

#[test]
fn refresh_keeps_the_cursor_position_when_its_entry_vanished() {
    let mut state = AppState::new(Location::local("/work"), Location::local("/"));
    update(&mut state, Msg::Refresh);
    load_listing(&mut state, 1, &["a", "b", "c", "d"]);
    update(&mut state, Msg::SetCursor(Some(entry("c").key())));

    // Unchanged entry: the cursor stays on it.
    update(&mut state, Msg::Refresh);
    load_listing(&mut state, 2, &["a", "b", "c", "d"]);
    assert_eq!(state.active_tab().cursor, Some(entry("c").key()));

    // "c" renamed to "e": the entry now at its old position gets the cursor,
    // not the first one.
    update(&mut state, Msg::Refresh);
    assert_eq!(state.active_tab().cursor_hint, Some(2));
    load_listing(&mut state, 3, &["a", "b", "d", "e"]);
    assert_eq!(state.active_tab().cursor, Some(entry("d").key()));
    assert_eq!(state.active_tab().cursor_hint, None);

    // Past the end it clamps to the last entry.
    update(&mut state, Msg::SetCursor(Some(entry("e").key())));
    update(&mut state, Msg::Refresh);
    load_listing(&mut state, 4, &["a", "b", "d"]);
    assert_eq!(state.active_tab().cursor, Some(entry("d").key()));
}

/// (entries, marked, cursor, removed, expected cursor) for deleting entries.
#[allow(clippy::type_complexity)]
fn deletion_cases() -> Vec<(
    Vec<&'static str>,
    Vec<&'static str>,
    &'static str,
    Vec<&'static str>,
    &'static str,
)> {
    vec![
        // One item in the middle: the next one takes its place.
        (vec!["a", "b", "c", "d"], vec![], "b", vec!["b"], "c"),
        // The last one: the previous one.
        (vec!["a", "b", "c", "d"], vec![], "d", vec!["d"], "c"),
        // The first one.
        (vec!["a", "b", "c"], vec![], "a", vec!["a"], "b"),
        // Several marked: the first survivor at or after the first deleted.
        (
            vec!["a", "b", "c", "d", "e"],
            vec!["b", "c"],
            "c",
            vec!["b", "c"],
            "d",
        ),
        (
            vec!["a", "b", "c", "d", "e"],
            vec!["b", "d"],
            "d",
            vec!["b", "d"],
            "c",
        ),
        // Marked items at the end: the last one before them.
        (
            vec!["a", "b", "c", "d"],
            vec!["c", "d"],
            "c",
            vec!["c", "d"],
            "b",
        ),
        // Everything marked is deleted from the top.
        (
            vec!["a", "b", "c", "d"],
            vec!["a", "b"],
            "b",
            vec!["a", "b"],
            "c",
        ),
        // The cursor survives: it stays.
        (
            vec!["a", "b", "c", "d"],
            vec!["a", "b"],
            "d",
            vec!["a", "b"],
            "d",
        ),
    ]
}

#[test]
fn refresh_after_deleting_entries_puts_the_cursor_on_the_nearest_survivor() {
    for (names, marked, cursor, removed, expected) in deletion_cases() {
        let mut state = AppState::new(Location::local("/work"), Location::local("/"));
        update(&mut state, Msg::Refresh);
        load_listing(&mut state, 1, &names);
        for name in &marked {
            update(&mut state, Msg::ToggleMarkEntry(entry(name).key()));
        }
        update(&mut state, Msg::SetCursor(Some(entry(cursor).key())));
        update(&mut state, Msg::Refresh);
        let remaining: Vec<_> = names
            .iter()
            .copied()
            .filter(|name| !removed.contains(name))
            .collect();
        load_listing(&mut state, 2, &remaining);
        assert_eq!(
            state.active_tab().cursor,
            Some(entry(expected).key()),
            "{names:?} marked {marked:?} cursor {cursor} removed {removed:?}"
        );
    }
}

#[test]
fn delta_after_deleting_entries_puts_the_cursor_on_the_nearest_survivor() {
    for (names, marked, cursor, removed, expected) in deletion_cases() {
        let mut state = AppState::new(Location::local("/work"), Location::local("/"));
        update(&mut state, Msg::Refresh);
        load_listing(&mut state, 1, &names);
        for name in &marked {
            update(&mut state, Msg::ToggleMarkEntry(entry(name).key()));
        }
        update(&mut state, Msg::SetCursor(Some(entry(cursor).key())));
        update(
            &mut state,
            Msg::ListingDelta {
                side: Side::Left,
                tab_id: 0,
                r#gen: 1,
                removed: removed.iter().map(|name| entry(name).key()).collect(),
                upserted: Vec::new(),
            },
        );
        assert_eq!(
            state.active_tab().cursor,
            Some(entry(expected).key()),
            "{names:?} marked {marked:?} cursor {cursor} removed {removed:?}"
        );
    }
}

#[test]
fn cursor_after_vanish_clamps_and_defaults_to_the_first_entry() {
    let keys: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|name| entry(name).key())
        .collect();
    assert_eq!(cursor_after_vanish(&keys, Some(1)), Some(keys[1].clone()));
    assert_eq!(cursor_after_vanish(&keys, Some(9)), Some(keys[2].clone()));
    assert_eq!(cursor_after_vanish(&keys, None), Some(keys[0].clone()));
    assert_eq!(cursor_after_vanish(&[], Some(3)), None);
}

#[test]
fn delta_preserves_marks_and_cursor_and_selects_neighbour_on_removal() {
    let mut state = AppState::new(Location::local("/work"), Location::local("/"));
    update(&mut state, Msg::Refresh);
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![entry("a"), entry("b"), entry("c")],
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
    update(&mut state, Msg::SetCursor(Some(entry("b").key())));
    update(&mut state, Msg::ToggleMark);
    update(
        &mut state,
        Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            removed: vec![],
            upserted: vec![entry("aa")],
        },
    );
    assert_eq!(state.active_tab().cursor, Some(entry("b").key()));
    assert!(state.active_tab().marks.contains(&entry("b").key()));
    update(
        &mut state,
        Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            removed: vec![entry("b").key()],
            upserted: vec![],
        },
    );
    assert_eq!(state.active_tab().cursor, Some(entry("c").key()));
    assert!(state.active_tab().marks.is_empty());
    update(
        &mut state,
        Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 0,
            removed: vec![entry("a").key()],
            upserted: vec![],
        },
    );
    assert!(
        state
            .active_tab()
            .listing
            .entries
            .iter()
            .any(|e| e.name == "a")
    );
}

/// The trash reports a change as every item removed and those that stay added
/// again: the cursor still goes where its item was, not to the top.
#[test]
fn delta_that_names_the_staying_entries_too_keeps_the_cursor_in_place() {
    let mut state = AppState::new(Location::local("/work"), Location::local("/"));
    update(&mut state, Msg::Refresh);
    let entries: Vec<_> = ["a", "b", "c", "d"].iter().map(|n| entry(n)).collect();
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: entries.clone(),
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
    update(&mut state, Msg::SetCursor(Some(entry("c").key())));
    update(
        &mut state,
        Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            removed: entries.iter().map(Entry::key).collect(),
            upserted: vec![entry("a"), entry("b"), entry("d")],
        },
    );
    assert_eq!(state.active_tab().cursor, Some(entry("d").key()));
}

#[test]
fn swapping_and_target_source_preserve_panel_identity() {
    let mut state = AppState::new(Location::local("/a"), Location::local("/b"));
    update(&mut state, Msg::SwapPanels);
    assert_eq!(state.active, Side::Right);
    assert_eq!(state.active_tab().location, Location::local("/a"));
    assert_eq!(
        state.panel(Side::Left).active_tab().location,
        Location::local("/b")
    );
    update(&mut state, Msg::TargetEqualsSource);
    assert_eq!(
        state.panel(Side::Left).active_tab().location,
        Location::local("/a")
    );
    assert_eq!(state.active, Side::Right);
    update(&mut state, Msg::SwitchActive);
    update(&mut state, Msg::HistoryBack);
    assert_eq!(state.active_tab().location, Location::local("/b"));
}

#[test]
fn set_custom_columns_resorts_and_drops_sorts_by_removed_columns() {
    let columns = |template: &str| {
        Arc::new(crate::CustomColumns::build(
            &crate::script::ScriptEngine::new(),
            &[crate::CustomColumnConfig {
                id: "c".to_owned(),
                template: template.to_owned(),
                ..crate::CustomColumnConfig::default()
            }],
        ))
    };
    let mut state = AppState::new(Location::local("/a"), Location::local("/b"));
    update(&mut state, Msg::SetCustomColumns(columns("{size}")));
    state.active_tab_mut().sort.key = SortKey::Custom("c".to_owned());
    let entries: Vec<_> = [("a", 30), ("b", 10), ("c", 20)]
        .into_iter()
        .map(|(name, size)| {
            Arc::new(Entry {
                name: name.into(),
                location: Location::local(format!("/a/{name}")),
                kind: crate::EntryKind::File,
                size: Some(size),
                modified: None,
                created: None,
                attrs: crate::Attrs::default(),
                content_type: None,
                extra: crate::Properties::default(),
            })
        })
        .collect();
    let tab = state.active_tab_mut();
    let mut listing = (*tab.listing).clone();
    listing.entries = entries;
    tab.listing = Arc::new(listing);
    let order = |state: &AppState| -> Vec<String> {
        state
            .active_tab()
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    update(&mut state, Msg::SetCustomColumns(columns("{size}")));
    assert_eq!(order(&state), ["b", "c", "a"]);
    update(&mut state, Msg::SetCustomColumns(columns("{-size}")));
    assert_eq!(order(&state), ["a", "c", "b"]);
    update(
        &mut state,
        Msg::SetCustomColumns(Arc::new(crate::CustomColumns::default())),
    );
    assert_eq!(state.active_tab().sort.key, SortKey::Name);
    assert_eq!(order(&state), ["a", "b", "c"]);
}

#[test]
fn refresh_tab_reloads_a_background_tab_in_place() {
    let mut state = AppState::new(Location::local("/a"), Location::local("/b"));
    update(&mut state, Msg::OpenTab);
    let background = state.panel(Side::Left).tabs[0].id;
    update(
        &mut state,
        Msg::SelectTab {
            side: Side::Left,
            index: 1,
        },
    );
    let effects = update(
        &mut state,
        Msg::RefreshTab {
            side: Side::Left,
            tab_id: background,
        },
    );
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::LoadListing { tab_id, location, .. }
            if *tab_id == background && *location == Location::local("/a")
    )));
    assert_eq!(
        state.panel(Side::Left).active_tab,
        1,
        "stays in the background"
    );
    // A tab that is gone is ignored.
    let effects = update(
        &mut state,
        Msg::RefreshTab {
            side: Side::Right,
            tab_id: background,
        },
    );
    assert_eq!(effects, Vec::new());
}

#[test]
fn navigate_tab_moves_a_background_tab() {
    let mut state = AppState::new(Location::local("/a"), Location::local("/b"));
    update(&mut state, Msg::OpenTab);
    let background = state.panel(Side::Left).tabs[0].id;
    update(
        &mut state,
        Msg::SelectTab {
            side: Side::Left,
            index: 1,
        },
    );
    let effects = update(
        &mut state,
        Msg::NavigateTab {
            side: Side::Left,
            tab_id: background,
            location: Location::local("/home"),
        },
    );
    assert_eq!(
        state.panel(Side::Left).tabs[0].location,
        Location::local("/home")
    );
    assert_eq!(
        state.panel(Side::Left).tabs[1].location,
        Location::local("/a")
    );
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::LoadListing { tab_id, .. } if *tab_id == background
    )));
    // A tab that is gone is ignored.
    let effects = update(
        &mut state,
        Msg::NavigateTab {
            side: Side::Right,
            tab_id: background,
            location: Location::local("/x"),
        },
    );
    assert_eq!(effects, Vec::new());
}

#[test]
fn mark_matching_marks_and_unmarks_by_name_and_conditions() {
    use std::time::{Duration, UNIX_EPOCH};
    let day = Duration::from_hours(24);
    let now = UNIX_EPOCH + 100 * day;
    let file = |name: &str, size: u64, age_days: u32| {
        let mut file = entry(name);
        file.kind = EntryKind::File;
        file.size = Some(size);
        file.modified = Some(now - day * age_days);
        file
    };
    let mut hidden = file(".old.txt", 9000, 30);
    hidden.attrs.hidden = true;
    let folder = {
        let mut folder = entry("dir.txt");
        folder.size = Some(4096);
        folder.modified = Some(now);
        folder
    };
    let mut state = AppState::default();
    update(&mut state, Msg::Refresh);
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            entries: vec![
                file("big.txt", 9000, 1),
                file("small.txt", 10, 1),
                file("old.txt", 9000, 30),
                file("big.md", 9000, 1),
                hidden,
                folder.clone(),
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
    let mark = |state: &mut AppState,
                mask: &str,
                set: &dyn Fn(&mut MarkConditionsConfig),
                sizes: Vec<(EntryKey, u64)>,
                marked: bool| {
        let mut config = MarkConditionsConfig::default();
        set(&mut config);
        update(
            state,
            Msg::MarkMatching(Box::new(MarkMatching {
                mask: Mask::parse(mask).unwrap(),
                conditions: Arc::new(config.conditions().unwrap()),
                folder_sizes: Arc::new(sizes.into_iter().collect()),
                now,
                marked,
            })),
        );
        let mut names: Vec<_> = state
            .active_tab()
            .marks
            .iter()
            .map(|key| key.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let big_recent = |c: &mut MarkConditionsConfig| {
        c.min_size = "1k".into();
        c.last_days = "7".into();
    };
    assert_eq!(
        mark(&mut state, "*.txt", &big_recent, vec![], true),
        ["big.txt"],
        "the folder's size is unknown, the old and the small file fail"
    );
    assert_eq!(
        mark(
            &mut state,
            "*.txt",
            &big_recent,
            vec![(folder.key(), 5000)],
            true
        ),
        ["big.txt", "dir.txt"]
    );
    assert_eq!(
        mark(
            &mut state,
            "*",
            &|c| c.kind = MarkKind::Folders,
            vec![],
            false
        ),
        ["big.txt"],
        "unmarking by attribute leaves the rest"
    );
    assert_eq!(
        mark(&mut state, "*", &|c| c.hidden = Tri::Yes, vec![], true),
        [".old.txt", "big.txt"]
    );
    // No conditions behaves like the plain mask.
    assert_eq!(
        mark(&mut state, "*.md", &|_| {}, vec![], true),
        [".old.txt", "big.md", "big.txt"]
    );
}

#[test]
fn dropping_a_view_mode_returns_its_tabs_to_full() {
    let mut state = AppState::default();
    update(&mut state, Msg::SetViewMode("custom-1".into()));
    update(&mut state, Msg::OpenTab);
    update(&mut state, Msg::OpenTab);
    let closed = state.active_tab().id;
    let side = state.active;
    update(
        &mut state,
        Msg::CloseTab {
            side,
            tab_id: closed,
        },
    );
    update(&mut state, Msg::SetViewMode("custom-2".into()));
    update(
        &mut state,
        Msg::SetPanelViewMode {
            side: side.other(),
            mode: "brief".into(),
        },
    );
    update(
        &mut state,
        Msg::DropViewModes {
            kept: vec!["custom-2".into()],
        },
    );
    let panel = state.panel(side);
    let views: Vec<_> = panel
        .tabs
        .iter()
        .map(|tab| tab.view_mode.as_str())
        .collect();
    assert_eq!(views, ["full", "custom-2"]);
    assert_eq!(panel.closed_tabs[0].view_mode, "full");
    assert_eq!(state.panel(side.other()).active_tab().view_mode, "brief");
}

#[test]
fn sorting_by_owner_follows_the_account_names_as_they_arrive() {
    let mut state = AppState::default();
    let tab_id = state.active_tab().id;
    update(&mut state, Msg::Refresh);
    let generation = state.active_tab().listing.generation;
    update(
        &mut state,
        Msg::SetSort(SortSpec {
            key: SortKey::Owner,
            ..SortSpec::default()
        }),
    );
    update(
        &mut state,
        Msg::ListingChunk {
            side: Side::Left,
            tab_id,
            r#gen: generation,
            entries: [("a", 2000), ("b", 1000)]
                .into_iter()
                .map(|(name, uid)| {
                    let mut file = entry(name);
                    file.kind = EntryKind::File;
                    file.location = Location::local("/tmp");
                    file.attrs.uid = Some(uid);
                    file
                })
                .collect(),
        },
    );
    let names = |state: &AppState| -> Vec<String> {
        state
            .active_tab()
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(names(&state), ["b", "a"], "by number without names");
    let found: crate::owner::AccountNames = [
        (2000, Some("amy".to_owned())),
        (1000, Some("zoe".to_owned())),
    ]
    .into();
    update(&mut state, Msg::SetAccountNames(found));
    assert_eq!(names(&state), ["a", "b"], "by name");
}

#[test]
fn leaving_an_archive_goes_to_the_folder_that_holds_it() {
    let mut state = AppState::new(Location::local("/work"), Location::local("/work"));
    let container = Location::local("/work/a.box");
    let inner = Location::Archive {
        container: Box::new(container.clone()),
        inner: crate::location::ArchivePath("folder".into()),
    };
    open(&mut state, inner);
    let (side, tab_id) = (state.active, state.active_tab().id);
    reduce(
        &mut state,
        Msg::LeaveArchive {
            side,
            tab_id,
            container: container.clone(),
        },
    );
    assert_eq!(state.active_tab().location, Location::local("/work"));
    assert_eq!(
        state.active_tab().cursor,
        Some(crate::EntryKey {
            location: container,
            name: "a.box".into()
        })
    );
}

#[test]
fn a_tab_leaves_the_places_of_a_plugin_for_where_it_was() {
    let place = |path: &str| Location::Remote {
        uri: format!("lcmd-plugin://5f@mail.org.example.mail/{path}"),
    };
    let mut state = AppState::new(Location::local("/work"), Location::local("/work"));
    open(&mut state, place(""));
    open(
        &mut state,
        Location::Archive {
            container: Box::new(place("INBOX/a.zip")),
            inner: crate::location::ArchivePath("folder".into()),
        },
    );
    let (side, tab_id) = (state.active, state.active_tab().id);
    let leave = |state: &mut AppState, plugin: &str| {
        reduce(
            state,
            Msg::LeavePlace {
                side,
                tab_id,
                plugins: [plugin.to_owned()].into(),
                home: Location::local("/home"),
            },
        );
        state.active_tab().location.clone()
    };
    assert_ne!(leave(&mut state, "other"), Location::local("/work"));
    assert_eq!(
        leave(&mut state, "org.example.mail"),
        Location::local("/work")
    );
    // Nothing before it: home.
    let mut state = AppState::new(place("INBOX"), Location::local("/work"));
    let (side, tab_id) = (state.active, state.active_tab().id);
    reduce(
        &mut state,
        Msg::LeavePlace {
            side,
            tab_id,
            plugins: ["org.example.mail".to_owned()].into(),
            home: Location::local("/home"),
        },
    );
    assert_eq!(state.active_tab().location, Location::local("/home"));
}

#[test]
fn the_parent_of_a_place_of_a_plugin_is_written_like_the_place() {
    let uri = |uri: &str| Location::Remote { uri: uri.into() };
    let root = uri("lcmd-plugin://5f@mail.org.example.mail/");
    assert_eq!(
        crate::parent_location(&uri("lcmd-plugin://5f@mail.org.example.mail/INBOX")),
        Some(root.clone())
    );
    assert_eq!(crate::parent_location(&root), None);
}
