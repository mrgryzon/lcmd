use std::collections::HashMap;

use crate::AppState;

pub type CommandId = String;

#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub id: CommandId,
    pub title: String,
    pub category: String,
    pub default_accels: Vec<String>,
    enabled: fn(&AppState) -> bool,
}

impl CommandSpec {
    pub fn new(
        id: impl Into<CommandId>,
        title: impl Into<String>,
        category: impl Into<String>,
        default_accels: Vec<String>,
        enabled: fn(&AppState) -> bool,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            category: category.into(),
            default_accels,
            enabled,
        }
    }

    pub fn enabled(&self, state: &AppState) -> bool {
        (self.enabled)(state)
    }
}

/// Commands in registration order; `iter` yields them in that order so that
/// every consumer (shortcuts screen, keyboard editor, toolbar editor) lists
/// them consistently.
#[derive(Clone, Debug, Default)]
pub struct CommandRegistry {
    commands: Vec<CommandSpec>,
    index: HashMap<CommandId, usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    DuplicateId(CommandId),
}

impl CommandRegistry {
    pub fn register(&mut self, command: CommandSpec) -> Result<(), RegistryError> {
        if self.index.contains_key(&command.id) {
            return Err(RegistryError::DuplicateId(command.id));
        }
        self.index.insert(command.id.clone(), self.commands.len());
        self.commands.push(command);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&CommandSpec> {
        self.index.get(id).map(|&index| &self.commands[index])
    }

    pub fn is_enabled(&self, id: &str, state: &AppState) -> bool {
        self.get(id).is_some_and(|command| command.enabled(state))
    }

    /// Commands in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &CommandSpec> {
        self.commands.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel_has_items(_state: &AppState) -> bool {
        true
    }

    #[test]
    fn registry_checks_command_availability_and_duplicate_ids() {
        let command = CommandSpec::new(
            "nav.up",
            "Go up",
            "Navigation",
            vec!["BackSpace".to_owned()],
            panel_has_items,
        );
        let mut registry = CommandRegistry::default();
        registry.register(command.clone()).unwrap();
        assert!(registry.is_enabled("nav.up", &AppState::default()));
        assert_eq!(
            registry.register(command),
            Err(RegistryError::DuplicateId("nav.up".to_owned()))
        );
        assert!(!registry.is_enabled("missing", &AppState::default()));
    }

    #[test]
    fn iteration_follows_registration_order() {
        let mut registry = CommandRegistry::default();
        for id in ["z.last", "a.first", "m.middle"] {
            registry
                .register(CommandSpec::new(
                    id,
                    id,
                    "Test",
                    Vec::new(),
                    panel_has_items,
                ))
                .unwrap();
        }
        let ids: Vec<_> = registry.iter().map(|command| command.id.as_str()).collect();
        assert_eq!(ids, ["z.last", "a.first", "m.middle"]);
        assert_eq!(registry.get("a.first").unwrap().id, "a.first");
    }
}
