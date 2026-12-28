use lcmd_core::{AppState, Effect, Location, Msg, Side, update};

#[test]
fn navigation_and_history_stay_in_the_selected_tab() {
    let mut state = AppState::new(Location::local("/start"), Location::local("/right"));
    let tab_id = state.active_tab().id;

    for (message, destination) in [
        (Msg::Navigate(Location::local("/one")), "/one"),
        (Msg::Navigate(Location::local("/one/two")), "/one/two"),
        (Msg::GoParent, "/one"),
        (Msg::HistoryBack, "/one/two"),
        (Msg::HistoryForward, "/one"),
        (
            Msg::HistoryJump {
                backwards: true,
                steps: 2,
            },
            "/one",
        ),
        (
            Msg::HistoryJump {
                backwards: false,
                steps: 2,
            },
            "/one",
        ),
    ] {
        let effects = update(&mut state, message);
        assert_eq!(state.panel(Side::Left).tabs.len(), 1);
        assert_eq!(state.active_tab().id, tab_id);
        assert_eq!(state.active_tab().location, Location::local(destination));
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::LoadListing { tab_id: id, location, .. }
                if *id == tab_id && location == &Location::local(destination)
        )));
    }

    assert_eq!(
        state
            .active_tab()
            .history
            .back_entries()
            .cloned()
            .collect::<Vec<_>>(),
        [
            Location::local("/start"),
            Location::local("/one"),
            Location::local("/one/two")
        ]
    );
    assert!(!state.active_tab().history.can_go_forward());
}
