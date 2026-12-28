//! The skins that are part of the program. Their files are in
//! `lcmd-app/resources/skins/<id>/`: `skin.toml` and `skin.css` are compiled
//! in here, pictures and icons are in the app's `GResource`.
//!
//! The ids are stored in the settings and must not change.

use super::Builtin;
use crate::n_;

/// The built-in skins, in the order Preferences lists them. Their style sheets
/// may not use `url()`.
pub const BUILTINS: &[Builtin] = &[
    Builtin {
        id: "ledger",
        // Translators: the name of a skin that looks like an account book (a ledger).
        name: n_!("Ledger"),
        toml: include_str!("../../../../lcmd-app/resources/skins/ledger/skin.toml"),
        css: Some(include_str!(
            "../../../../lcmd-app/resources/skins/ledger/skin.css"
        )),
        resources: Some("/io/github/mrgryzon/lcmd/skins/ledger"),
    },
    Builtin {
        id: "linen",
        // Translators: the name of a warm skin with little contrast (the cloth).
        name: n_!("Linen"),
        toml: include_str!("../../../../lcmd-app/resources/skins/linen/skin.toml"),
        css: Some(include_str!(
            "../../../../lcmd-app/resources/skins/linen/skin.css"
        )),
        resources: Some("/io/github/mrgryzon/lcmd/skins/linen"),
    },
    Builtin {
        id: "blossom",
        // Translators: the name of a skin after Japanese cherry blossom (sakura).
        name: n_!("Blossom"),
        toml: include_str!("../../../../lcmd-app/resources/skins/blossom/skin.toml"),
        css: Some(include_str!(
            "../../../../lcmd-app/resources/skins/blossom/skin.css"
        )),
        resources: Some("/io/github/mrgryzon/lcmd/skins/blossom"),
    },
    Builtin {
        id: "pixels",
        // Translators: the name of a skin drawn in large pixels, like an old handheld game.
        name: n_!("Pixels"),
        toml: include_str!("../../../../lcmd-app/resources/skins/pixels/skin.toml"),
        css: Some(include_str!(
            "../../../../lcmd-app/resources/skins/pixels/skin.css"
        )),
        resources: Some("/io/github/mrgryzon/lcmd/skins/pixels"),
    },
    Builtin {
        id: "pitch",
        // Translators: the name of a skin that is black all over.
        name: n_!("Pitch black"),
        toml: include_str!("../../../../lcmd-app/resources/skins/pitch/skin.toml"),
        css: Some(include_str!(
            "../../../../lcmd-app/resources/skins/pitch/skin.css"
        )),
        resources: None,
    },
];
