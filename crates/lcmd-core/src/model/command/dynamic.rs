//! Commands added, renamed and removed while lcmd runs: user commands
//! (`user.<id>`) and, later, plugin commands (`plugin.<id>`).
//!
//! The built-in commands are a constant catalog in the app layer; this list
//! holds the rest as plain data with owned strings. The app keeps one list
//! per process and tells its surfaces (toolbar, function-key bar, menus,
//! palette, keyboard editor) when it changes.

use thiserror::Error;

/// Id prefixes reserved for commands added at run time. No built-in command
/// id starts with one of them.
pub const DYNAMIC_PREFIXES: &[&str] = &["user.", "plugin."];

/// Category of a dynamic command that names none (a message id of the app's
/// category list, so it is translated where shown).
pub const DEFAULT_DYNAMIC_CATEGORY: &str = "User commands";

/// Icon of a dynamic command that names none.
pub const DEFAULT_DYNAMIC_ICON: &str = "system-run-symbolic";

/// One command added at run time. Its title is shown as it is (not
/// translated); the category is a message id when it equals a built-in
/// category and shown as it is otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynamicCommand {
    /// `user.<name>` or `plugin.<name>`.
    pub id: String,
    pub title: String,
    pub icon: String,
    pub category: String,
    /// Default accelerator in GTK syntax; the user's configuration wins.
    pub default_accel: Option<String>,
}

impl DynamicCommand {
    /// A command with the default icon and category and no accelerator.
    #[must_use]
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            icon: DEFAULT_DYNAMIC_ICON.to_owned(),
            category: DEFAULT_DYNAMIC_CATEGORY.to_owned(),
            default_accel: None,
        }
    }

    #[must_use]
    pub fn with_icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = icon.into();
        self
    }

    #[must_use]
    pub fn with_category(mut self, category: impl Into<String>) -> Self {
        self.category = category.into();
        self
    }

    #[must_use]
    pub fn with_default_accel(mut self, accelerator: impl Into<String>) -> Self {
        self.default_accel = Some(accelerator.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DynamicCommandError {
    /// The id does not start with a reserved prefix, has nothing after it,
    /// or holds characters other than letters, digits, `.`, `-` and `_`.
    #[error("invalid command id: {0}")]
    InvalidId(String),
    #[error("command id already in use: {0}")]
    Duplicate(String),
    #[error("no such command: {0}")]
    Unknown(String),
}

/// Whether `id` is an id a dynamic command may have.
#[must_use]
pub fn is_dynamic_id(id: &str) -> bool {
    DYNAMIC_PREFIXES.iter().any(|prefix| {
        id.strip_prefix(prefix).is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
    })
}

/// The commands added at run time, in the order they were added. `version`
/// grows with every change, so a surface can tell whether it is up to date.
#[derive(Clone, Debug, Default)]
pub struct DynamicCommands {
    commands: Vec<DynamicCommand>,
    version: u64,
}

impl DynamicCommands {
    /// Adds a command.
    ///
    /// # Errors
    /// [`DynamicCommandError::InvalidId`] or [`DynamicCommandError::Duplicate`].
    pub fn add(&mut self, command: DynamicCommand) -> Result<(), DynamicCommandError> {
        if !is_dynamic_id(&command.id) {
            return Err(DynamicCommandError::InvalidId(command.id));
        }
        if self.get(&command.id).is_some() {
            return Err(DynamicCommandError::Duplicate(command.id));
        }
        self.commands.push(command);
        self.version += 1;
        Ok(())
    }

    /// Replaces the title, icon, category and default accelerator of the
    /// command with the same id (its place in the list stays).
    ///
    /// # Errors
    /// [`DynamicCommandError::Unknown`].
    pub fn update(&mut self, command: DynamicCommand) -> Result<(), DynamicCommandError> {
        let slot = self
            .commands
            .iter_mut()
            .find(|known| known.id == command.id)
            .ok_or_else(|| DynamicCommandError::Unknown(command.id.clone()))?;
        if *slot != command {
            *slot = command;
            self.version += 1;
        }
        Ok(())
    }

    /// Removes a command; reports whether there was one.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.commands.len();
        self.commands.retain(|command| command.id != id);
        let removed = self.commands.len() != before;
        if removed {
            self.version += 1;
        }
        removed
    }

    /// Replaces the whole list (one change, however many commands). Commands
    /// with an invalid or repeated id are skipped and returned as errors.
    pub fn replace_all(
        &mut self,
        commands: impl IntoIterator<Item = DynamicCommand>,
    ) -> Vec<DynamicCommandError> {
        let mut next = Self::default();
        let errors = commands
            .into_iter()
            .filter_map(|command| next.add(command).err())
            .collect();
        if next.commands != self.commands {
            self.commands = next.commands;
            self.version += 1;
        }
        errors
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&DynamicCommand> {
        self.commands.iter().find(|command| command.id == id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &DynamicCommand> {
        self.commands.iter()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(id: &str) -> DynamicCommand {
        DynamicCommand::new(id, format!("Title of {id}"))
    }

    #[test]
    fn ids_need_a_reserved_prefix_and_a_plain_name() {
        for good in ["user.a", "user.my-tool_2.x", "plugin.git"] {
            assert!(is_dynamic_id(good), "{good}");
        }
        for bad in [
            "", "user.", "plugin.", "nav.up", "user", "user.a b", "user.é", "xuser.a",
        ] {
            assert!(!is_dynamic_id(bad), "{bad}");
        }
    }

    #[test]
    fn add_update_remove_keep_order_and_count_versions() {
        let mut list = DynamicCommands::default();
        assert_eq!(list.version(), 0);
        list.add(command("user.a")).unwrap();
        list.add(command("user.b")).unwrap();
        assert_eq!(list.version(), 2);
        assert_eq!(
            list.add(command("user.a")),
            Err(DynamicCommandError::Duplicate("user.a".to_owned()))
        );
        assert_eq!(
            list.add(command("nav.up")),
            Err(DynamicCommandError::InvalidId("nav.up".to_owned()))
        );
        assert_eq!(list.version(), 2);

        list.update(command("user.a").with_icon("folder-symbolic"))
            .unwrap();
        assert_eq!(list.get("user.a").unwrap().icon, "folder-symbolic");
        assert_eq!(list.version(), 3);
        // The same data again is not a change.
        list.update(command("user.a").with_icon("folder-symbolic"))
            .unwrap();
        assert_eq!(list.version(), 3);
        assert_eq!(
            list.update(command("user.zzz")),
            Err(DynamicCommandError::Unknown("user.zzz".to_owned()))
        );

        assert!(list.remove("user.a"));
        assert!(!list.remove("user.a"));
        let ids: Vec<_> = list.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["user.b"]);
        assert_eq!(list.version(), 4);
    }

    #[test]
    fn replace_all_is_one_change_and_reports_bad_entries() {
        let mut list = DynamicCommands::default();
        let errors = list.replace_all([
            command("user.a"),
            command("user.a"),
            command("bad"),
            command("plugin.p"),
        ]);
        assert_eq!(errors.len(), 2);
        assert_eq!(list.len(), 2);
        assert_eq!(list.version(), 1);
        assert_eq!(
            list.replace_all([command("user.a"), command("plugin.p")])
                .len(),
            0
        );
        assert_eq!(list.version(), 1);
    }
}
