//! Removing one entry of the settings so that it can be put back.
//!
//! Each function takes one entry out of a [`Config`] and returns a
//! [`Removal`]: the entry, its place and what else the removal changed.
//! [`Removal::restore`] puts that entry back into the configuration as it is
//! by then, never an old copy of it, so changes made in between stay. A name,
//! id or shortcut that was taken meanwhile is not taken back: the entry is
//! restored without it and a [`Note`] says so.

use crate::network::NetworkLocation;
use crate::{
    BookmarkConfig, ColorRuleConfig, ColumnConfig, Config, CustomColumnConfig, LaunchRule,
    RenamePreset, RenameScript, SavedPattern, UserCommandConfig, ViewModeConfig,
    custom_column_view_id, remove_view_column, suggest_custom_column_id, suggest_user_command_id,
};

/// A column a removal took out of a view mode.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewColumn {
    pub mode: String,
    pub position: usize,
    pub column: ColumnConfig,
}

/// What was removed.
#[derive(Clone, Debug, PartialEq)]
pub enum Removed {
    Bookmark(BookmarkConfig),
    ColorRule(ColorRuleConfig),
    LaunchRule(Box<LaunchRule>),
    SavedPattern(SavedPattern),
    /// The command id of a toolbar button.
    ToolbarButton(String),
    /// The shortcuts of a command: what `keymap.bindings` held for it, and the
    /// keys it had (from there or the defaults).
    Shortcuts {
        command: String,
        configured: Option<Vec<String>>,
        keys: Vec<String>,
    },
    UserCommand(Box<UserCommandConfig>),
    ViewMode(Box<ViewModeConfig>),
    CustomColumn {
        column: Box<CustomColumnConfig>,
        views: Vec<ViewColumn>,
        /// Another definition had the same id already.
        shared_id: bool,
    },
    RenamePreset(Box<RenamePreset>),
    RenameScript(RenameScript),
    NetworkLocation(Box<NetworkLocation>),
}

/// One removed entry and its place in its list.
#[derive(Clone, Debug, PartialEq)]
pub struct Removal {
    pub index: usize,
    pub item: Removed,
}

/// Where a restored entry differs from the removed one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    /// It is there again already (added again by hand); nothing was changed.
    AlreadyThere,
    /// Its name was taken: it is back under `to`.
    Renamed { from: String, to: String },
    /// Another entry of the same kind has the same name.
    SameName(String),
    /// Its id was taken: it is back as `to`, without what referred to `from`.
    NewId { from: String, to: String },
    /// A key of its shortcuts belongs to another command now.
    ShortcutTaken { key: String, owner: String },
    /// The command was given other shortcuts meanwhile; those are kept.
    ShortcutsChanged,
}

/// The result of [`Removal::restore`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    /// The place of the entry in its list now.
    pub index: usize,
    /// The name or id it has now.
    pub name: String,
    pub notes: Vec<Note>,
}

/// The command, other than the given one, that uses a key.
pub type ShortcutOwner<'a> = dyn Fn(&Config, &str, &str) -> Option<String> + 'a;

/// A name like the given one for which the test is false.
pub type FreeName<'a> = dyn Fn(&str, &dyn Fn(&str) -> bool) -> String + 'a;

/// What restoring asks the application.
pub struct RestoreContext<'a> {
    /// The command, other than `command`, that uses the key now.
    pub shortcut_owner: &'a ShortcutOwner<'a>,
    /// Whether two toolbar ids stand for the same command.
    pub same_command: &'a dyn Fn(&str, &str) -> bool,
    /// A name like `name` for which `taken` is false.
    pub free_name: &'a FreeName<'a>,
}

fn take<T>(list: &mut Vec<T>, index: usize) -> Option<T> {
    (index < list.len()).then(|| list.remove(index))
}

/// Inserts `item` at `index`, or at the end of a list that is shorter now.
fn put<T>(list: &mut Vec<T>, index: usize, item: T) -> usize {
    let index = index.min(list.len());
    list.insert(index, item);
    index
}

fn removal(index: usize, item: Removed) -> Removal {
    Removal { index, item }
}

pub fn remove_bookmark(config: &mut Config, index: usize) -> Option<Removal> {
    let entry = take(&mut config.places.bookmarks, index)?;
    Some(removal(index, Removed::Bookmark(entry)))
}

pub fn remove_color_rule(config: &mut Config, index: usize) -> Option<Removal> {
    let entry = take(&mut config.color_rules, index)?;
    Some(removal(index, Removed::ColorRule(entry)))
}

pub fn remove_launch_rule(config: &mut Config, index: usize) -> Option<Removal> {
    let entry = take(&mut config.programs.rules, index)?;
    Some(removal(index, Removed::LaunchRule(Box::new(entry))))
}

pub fn remove_saved_pattern(config: &mut Config, index: usize) -> Option<Removal> {
    let entry = take(&mut config.patterns.saved, index)?;
    Some(removal(index, Removed::SavedPattern(entry)))
}

pub fn remove_toolbar_button(config: &mut Config, index: usize) -> Option<Removal> {
    let entry = take(&mut config.toolbar, index)?;
    Some(removal(index, Removed::ToolbarButton(entry)))
}

/// Leaves `command` without shortcuts; `keys` are the ones it has now.
pub fn remove_shortcuts(config: &mut Config, command: &str, keys: &[String]) -> Option<Removal> {
    if keys.is_empty() {
        return None;
    }
    let configured = config
        .keymap
        .bindings
        .insert(command.to_owned(), Vec::new());
    Some(removal(
        0,
        Removed::Shortcuts {
            command: command.to_owned(),
            configured,
            keys: keys.to_vec(),
        },
    ))
}

/// The shortcut and toolbar button of the command stay in the configuration,
/// unused until a command of that id exists again.
pub fn remove_user_command(config: &mut Config, index: usize) -> Option<Removal> {
    let entry = take(&mut config.user_commands, index)?;
    Some(removal(index, Removed::UserCommand(Box::new(entry))))
}

pub fn remove_view_mode(config: &mut Config, id: &str) -> Option<Removal> {
    let index = config.view_modes.iter().position(|mode| mode.id == id)?;
    let entry = take(&mut config.view_modes, index)?;
    Some(removal(index, Removed::ViewMode(Box::new(entry))))
}

/// Also takes the column out of every view mode, unless another definition
/// has its id.
pub fn remove_custom_column(config: &mut Config, index: usize) -> Option<Removal> {
    let column = take(&mut config.custom_columns, index)?;
    let shared_id = config
        .custom_columns
        .iter()
        .any(|other| other.id == column.id);
    let mut views = Vec::new();
    if !shared_id {
        let view_id = custom_column_view_id(&column.id);
        for mode in &config.view_modes {
            views.extend(
                mode.columns
                    .iter()
                    .enumerate()
                    .filter(|(_, candidate)| candidate.id == view_id)
                    .map(|(position, candidate)| ViewColumn {
                        mode: mode.id.clone(),
                        position,
                        column: candidate.clone(),
                    }),
            );
        }
        remove_view_column(&mut config.view_modes, &view_id);
    }
    Some(removal(
        index,
        Removed::CustomColumn {
            column: Box::new(column),
            views,
            shared_id,
        },
    ))
}

pub fn remove_rename_preset(config: &mut Config, name: &str) -> Option<Removal> {
    let name = name.trim();
    let presets = &mut config.rename.presets;
    let index = presets.iter().position(|preset| preset.name == name)?;
    let entry = take(presets, index)?;
    Some(removal(index, Removed::RenamePreset(Box::new(entry))))
}

pub fn remove_rename_script(config: &mut Config, name: &str) -> Option<Removal> {
    let name = name.trim();
    let scripts = &mut config.rename.scripts;
    let index = scripts.iter().position(|script| script.name == name)?;
    let entry = take(scripts, index)?;
    Some(removal(index, Removed::RenameScript(entry)))
}

/// Only the entry: the caller does not use this for a location with a saved
/// password, which removing would delete for good.
pub fn remove_network_location(config: &mut Config, id: &str) -> Option<Removal> {
    let locations = &mut config.network.locations;
    let index = locations.iter().position(|item| item.id == id)?;
    let entry = take(locations, index)?;
    Some(removal(index, Removed::NetworkLocation(Box::new(entry))))
}

impl Removal {
    /// The settings the removal and its undo change, in the order to save
    /// them.
    #[must_use]
    pub fn keys(&self) -> &'static [&'static str] {
        match &self.item {
            Removed::Bookmark(_) => &["places.bookmarks"],
            Removed::ColorRule(_) => &["color_rules"],
            Removed::LaunchRule(_) => &["programs.rules"],
            Removed::SavedPattern(_) => &["patterns.saved"],
            Removed::ToolbarButton(_) => &["toolbar"],
            Removed::Shortcuts { .. } => &["keymap.bindings"],
            Removed::UserCommand(_) => &["user_commands"],
            Removed::ViewMode(_) => &["view_modes"],
            // The columns are compiled last, which shows them.
            Removed::CustomColumn { views, .. } if views.is_empty() => &["custom_columns"],
            Removed::CustomColumn { .. } => &["view_modes", "custom_columns"],
            Removed::RenamePreset(_) | Removed::RenameScript(_) => &["rename"],
            Removed::NetworkLocation(_) => &["network.locations"],
        }
    }

    /// Puts the entry back into `config`.
    #[allow(clippy::too_many_lines)]
    pub fn restore(&self, config: &mut Config, context: &RestoreContext<'_>) -> Restored {
        let at = self.index;
        let mut notes = Vec::new();
        let (index, name) = match &self.item {
            Removed::Bookmark(entry) => {
                let list = &mut config.places.bookmarks;
                let index = list
                    .iter()
                    .position(|other| other.location == entry.location);
                let index = if let Some(index) = index {
                    notes.push(Note::AlreadyThere);
                    index
                } else {
                    put(list, at, entry.clone())
                };
                (index, entry.location.clone())
            }
            Removed::ColorRule(entry) => (
                put(&mut config.color_rules, at, entry.clone()),
                entry.mask.clone(),
            ),
            Removed::LaunchRule(entry) => (
                put(&mut config.programs.rules, at, (**entry).clone()),
                entry.mask.clone(),
            ),
            Removed::SavedPattern(entry) => {
                let list = &mut config.patterns.saved;
                let mut entry = entry.clone();
                entry.name = unique_name(&entry.name, context, &mut notes, |name| {
                    list.iter().any(|other| other.name == name)
                });
                let name = entry.name.clone();
                (put(list, at, entry), name)
            }
            Removed::ToolbarButton(id) => {
                let list = &mut config.toolbar;
                let found = list
                    .iter()
                    .position(|other| (context.same_command)(other, id));
                let index = if let Some(index) = found {
                    notes.push(Note::AlreadyThere);
                    index
                } else {
                    put(list, at, id.clone())
                };
                (index, id.clone())
            }
            Removed::Shortcuts {
                command,
                configured,
                keys,
            } => {
                restore_shortcuts(
                    config,
                    context,
                    command,
                    configured.as_ref(),
                    keys,
                    &mut notes,
                );
                (0, command.clone())
            }
            Removed::UserCommand(entry) => {
                let mut entry = (**entry).clone();
                let taken = |id: &str| config.user_commands.iter().any(|other| other.id == id);
                if taken(&entry.id) {
                    let id = suggest_user_command_id(&entry.id, taken);
                    notes.push(Note::NewId {
                        from: entry.id.clone(),
                        to: id.clone(),
                    });
                    entry.id = id;
                } else {
                    give_back_keys(config, context, &entry.command_id(), &mut notes);
                }
                if config
                    .user_commands
                    .iter()
                    .any(|other| other.display_title() == entry.display_title())
                {
                    notes.push(Note::SameName(entry.display_title().to_owned()));
                }
                let id = entry.id.clone();
                (put(&mut config.user_commands, at, entry), id)
            }
            Removed::ViewMode(entry) => {
                let mut entry = (**entry).clone();
                let taken = |id: &str| config.view_modes.iter().any(|other| other.id == id);
                if taken(&entry.id) {
                    let mut number = 1_usize;
                    let id = loop {
                        let id = format!("custom-{number}");
                        if !taken(&id) {
                            break id;
                        }
                        number += 1;
                    };
                    entry.id = id;
                }
                if config
                    .view_modes
                    .iter()
                    .any(|other| other.name == entry.name)
                {
                    notes.push(Note::SameName(entry.name.clone()));
                }
                let id = entry.id.clone();
                (put(&mut config.view_modes, at, entry), id)
            }
            Removed::CustomColumn {
                column,
                views,
                shared_id,
            } => {
                let mut column = (**column).clone();
                let taken = |id: &str| config.custom_columns.iter().any(|other| other.id == id);
                if !shared_id && taken(&column.id) {
                    let id = suggest_custom_column_id(&column.id, taken);
                    notes.push(Note::NewId {
                        from: column.id.clone(),
                        to: id.clone(),
                    });
                    column.id = id;
                }
                if !column.title.is_empty()
                    && config
                        .custom_columns
                        .iter()
                        .any(|other| other.title == column.title)
                {
                    notes.push(Note::SameName(column.title.clone()));
                }
                let view_id = custom_column_view_id(&column.id);
                for view in views {
                    let Some(mode) = config
                        .view_modes
                        .iter_mut()
                        .find(|mode| mode.id == view.mode)
                    else {
                        continue;
                    };
                    if !mode.columns.iter().any(|other| other.id == view_id) {
                        let mut shown = view.column.clone();
                        shown.id.clone_from(&view_id);
                        put(&mut mode.columns, view.position, shown);
                    }
                }
                let id = column.id.clone();
                (put(&mut config.custom_columns, at, column), id)
            }
            Removed::RenamePreset(entry) => {
                let list = &mut config.rename.presets;
                let mut entry = (**entry).clone();
                entry.name = unique_name(&entry.name, context, &mut notes, |name| {
                    list.iter().any(|other| other.name == name)
                });
                let name = entry.name.clone();
                (put(list, at, entry), name)
            }
            Removed::RenameScript(entry) => {
                let list = &mut config.rename.scripts;
                let mut entry = entry.clone();
                entry.name = unique_name(&entry.name, context, &mut notes, |name| {
                    list.iter().any(|other| other.name == name)
                });
                let name = entry.name.clone();
                (put(list, at, entry), name)
            }
            Removed::NetworkLocation(entry) => {
                let list = &mut config.network.locations;
                let found = list.iter().position(|other| other.id == entry.id);
                let index = if let Some(index) = found {
                    notes.push(Note::AlreadyThere);
                    index
                } else {
                    if list
                        .iter()
                        .any(|other| other.display_name() == entry.display_name())
                    {
                        notes.push(Note::SameName(entry.display_name()));
                    }
                    put(list, at, (**entry).clone())
                };
                (index, entry.id.clone())
            }
        };
        Restored { index, name, notes }
    }
}

fn unique_name(
    name: &str,
    context: &RestoreContext<'_>,
    notes: &mut Vec<Note>,
    taken: impl Fn(&str) -> bool,
) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    let to = (context.free_name)(name, &taken);
    notes.push(Note::Renamed {
        from: name.to_owned(),
        to: to.clone(),
    });
    to
}

/// Drops from the configured shortcuts of `command` (which is coming back)
/// the keys another command uses now.
fn give_back_keys(
    config: &mut Config,
    context: &RestoreContext<'_>,
    command: &str,
    notes: &mut Vec<Note>,
) {
    let Some(keys) = config.keymap.bindings.get(command).cloned() else {
        return;
    };
    let free = free_keys(config, context, command, &keys, notes);
    if free.len() != keys.len() {
        config.keymap.bindings.insert(command.to_owned(), free);
    }
}

fn free_keys(
    config: &Config,
    context: &RestoreContext<'_>,
    command: &str,
    keys: &[String],
    notes: &mut Vec<Note>,
) -> Vec<String> {
    let mut free = Vec::new();
    for key in keys {
        match (context.shortcut_owner)(config, command, key) {
            Some(owner) => notes.push(Note::ShortcutTaken {
                key: key.clone(),
                owner,
            }),
            None => free.push(key.clone()),
        }
    }
    free
}

fn restore_shortcuts(
    config: &mut Config,
    context: &RestoreContext<'_>,
    command: &str,
    configured: Option<&Vec<String>>,
    keys: &[String],
    notes: &mut Vec<Note>,
) {
    match config.keymap.bindings.get(command) {
        Some(now) if now.is_empty() => {}
        now => {
            if now != configured {
                notes.push(Note::ShortcutsChanged);
            }
            return;
        }
    }
    let free = free_keys(config, context, command, keys, notes);
    let bindings = &mut config.keymap.bindings;
    if free.len() != keys.len() {
        bindings.insert(command.to_owned(), free);
    } else if let Some(configured) = configured {
        bindings.insert(command.to_owned(), configured.clone());
    } else {
        bindings.remove(command);
    }
}

#[cfg(test)]
#[path = "removal_tests.rs"]
mod tests;
