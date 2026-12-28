use super::*;

const NONE: DragAction = DragAction::empty();
const COPY: DragAction = DragAction::COPY;
const MOVE: DragAction = DragAction::MOVE;
const BOTH: DragAction = DRAG_ACTIONS;

const NO_KEY: ModifierType = ModifierType::empty();
const CTRL: ModifierType = ModifierType::CONTROL_MASK;
const SHIFT: ModifierType = ModifierType::SHIFT_MASK;
const CTRL_SHIFT: ModifierType = CTRL.union(SHIFT);

const OFFERS: [DragAction; 4] = [BOTH, COPY, MOVE, NONE];
const MODIFIERS: [ModifierType; 4] = [NO_KEY, CTRL, SHIFT, CTRL_SHIFT];

/// `(modifiers, plain drag moves, the drop moves)`.
const BY_MODIFIERS: [(ModifierType, bool, bool); 8] = [
    (NO_KEY, false, false),
    (NO_KEY, true, true),
    (CTRL, false, false),
    (CTRL, true, false),
    (SHIFT, false, true),
    (SHIFT, true, true),
    (CTRL_SHIFT, false, false),
    (CTRL_SHIFT, true, false),
];

#[test]
fn lcmd_reads_the_modifiers_where_the_display_gives_them() {
    // Whatever the source offers and the display selected.
    for (modifiers, plain, moves) in BY_MODIFIERS {
        for offered in OFFERS {
            for selected in OFFERS {
                for stale in [false, true] {
                    let keys = DropKeys {
                        keys: DragKeys::Application,
                        offered,
                        selected,
                        stale,
                        modifiers,
                    };
                    assert_eq!(keys.moves(plain), moves, "{keys:?}, plain {plain}");
                }
            }
        }
    }
}

/// Ctrl held over a drag from Explorer: lcmd has no focus and sees no key, but
/// GDK has narrowed the actions to "copy".
#[test]
fn on_windows_a_drop_narrowed_to_copy_never_moves() {
    for modifiers in MODIFIERS {
        for plain_moves in [false, true] {
            let drop = |selected| DropKeys {
                keys: DragKeys::Windows,
                selected,
                ..DropKeys::pressed(modifiers)
            };
            assert!(!drop(COPY).moves(plain_moves), "{modifiers:?}");
            assert_eq!(
                drop(BOTH).moves(plain_moves),
                DropKeys::pressed(modifiers).moves(plain_moves),
                "{modifiers:?}"
            );
        }
    }
}

#[test]
fn on_windows_the_keys_of_another_program_s_drag_are_not_believed() {
    let ctrl = ModifierType::CONTROL_MASK;
    let none = ModifierType::empty();
    assert_eq!(known_modifiers(DragKeys::Windows, false, ctrl), none);
    assert_eq!(known_modifiers(DragKeys::Windows, true, ctrl), ctrl);
    assert_eq!(known_modifiers(DragKeys::Application, false, ctrl), ctrl);
}

#[test]
fn a_compositor_decides_with_the_action_it_selected() {
    // (selected, stale, plain drag moves, the drop moves)
    let cases = [
        (COPY, false, false, false),
        // Ctrl on one file system.
        (COPY, false, true, false),
        (COPY, true, false, false),
        (COPY, true, true, false),
        // Shift between file systems.
        (MOVE, false, false, true),
        (MOVE, false, true, true),
        // Perhaps the answer for the panel the drag came from.
        (MOVE, true, false, false),
        (MOVE, true, true, true),
    ];
    for (selected, stale, plain, moves) in cases {
        // The modifiers a window without the keyboard focus sees say nothing.
        for modifiers in MODIFIERS {
            for offered in OFFERS {
                let keys = DropKeys {
                    keys: DragKeys::Compositor,
                    offered,
                    selected,
                    stale,
                    modifiers,
                };
                // A source that only moves left the compositor no choice.
                let moves = moves && (plain || offered.contains(COPY));
                assert_eq!(keys.moves(plain), moves, "{keys:?}, plain {plain}");
            }
        }
    }
}

#[test]
fn without_an_answer_of_the_compositor_a_drop_is_a_plain_one() {
    for selected in [NONE, BOTH] {
        for stale in [false, true] {
            for (modifiers, plain, moves) in BY_MODIFIERS {
                for offered in OFFERS {
                    let keys = DropKeys {
                        keys: DragKeys::Compositor,
                        offered,
                        selected,
                        stale,
                        modifiers,
                    };
                    // Never a move the source does not allow.
                    let moves = moves && offered.contains(MOVE);
                    assert_eq!(keys.moves(plain), moves, "{keys:?}, plain {plain}");
                }
            }
        }
    }
}

#[test]
fn a_hovering_drag_prefers_what_it_does_without_keys() {
    for modifiers in MODIFIERS {
        for offered in OFFERS {
            for (plain, action) in [(None, COPY), (Some(false), COPY), (Some(true), MOVE)] {
                assert_eq!(
                    hover_action(DragKeys::Compositor, offered, modifiers, plain),
                    action,
                    "{offered:?} {modifiers:?} {plain:?}"
                );
            }
        }
    }
}

#[test]
fn where_lcmd_reads_the_keys_a_hovering_drag_shows_them() {
    for (modifiers, plain, moves) in BY_MODIFIERS {
        let wanted = if moves { MOVE } else { COPY };
        let hover = |offered| hover_action(DragKeys::Application, offered, modifiers, Some(plain));
        assert_eq!(hover(BOTH), wanted);
        assert_eq!(hover(BOTH | DragAction::LINK), wanted);
        // One action at most, and only one the source offers.
        assert_eq!(hover(COPY), COPY);
        assert_eq!(hover(MOVE), MOVE);
        assert_eq!(hover(DragAction::LINK), NONE);
        // The files of another program are not known yet.
        assert_eq!(
            hover_action(DragKeys::Application, BOTH, modifiers, None),
            COPY
        );
    }
}

#[test]
fn the_source_is_never_told_that_its_files_were_moved() {
    for (offered, told) in [
        (BOTH, COPY),
        (BOTH | DragAction::LINK, COPY),
        (COPY, COPY),
        (MOVE, NONE),
        (NONE, NONE),
    ] {
        assert_eq!(finish_action(offered), told, "{offered:?}");
    }
}

#[test]
fn a_choice_is_stale_only_right_after_the_preference_changed() {
    let mut hover = Hover {
        drop: glib::WeakRef::new(),
        over: None,
        row: None,
        offered: BOTH,
        at_motion: BOTH,
        files: None,
        plain: None,
        told: None,
    };
    assert!(!hover.stale(MOVE));
    hover.tell(MOVE);
    assert!(!hover.stale(MOVE));
    // From a panel where the drag moves to one where it copies.
    hover.tell(COPY);
    hover.tell(COPY);
    assert!(hover.stale(MOVE));
    assert!(!hover.stale(COPY));
    let (action, _, before) = hover.told.unwrap();
    let earlier = Instant::now().checked_sub(ANSWER_TIME).unwrap();
    hover.told = Some((action, earlier, before));
    assert!(!hover.stale(MOVE));
}

#[test]
fn a_plain_drag_moves_only_within_one_place() {
    // Any file and folder of one file system.
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let file = folder.join("Cargo.toml");
    let target = Location::local(&folder);
    let remote = |uri: &str| Location::Remote { uri: uri.into() };

    let local = DroppedFiles::Local(vec![file.clone()]);
    assert!(local.plain_moves(&target));
    assert!(!local.plain_moves(&remote("sftp://host/")));
    let mixed = DroppedFiles::Internal(vec![Location::local(&file), remote("sftp://host/a")]);
    assert!(!mixed.plain_moves(&target));
    let server = DroppedFiles::Internal(vec![remote("sftp://host/a")]);
    assert!(server.plain_moves(&remote("sftp://host/b")));
    assert!(!server.plain_moves(&target));
}
