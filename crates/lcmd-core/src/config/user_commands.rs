//! `[[user_commands]]` in `settings.toml`: commands the user defines.
//!
//! A command of kind `program` runs an external program with arguments built
//! from templates (see [`crate::user_program`]); kind `script` runs a Rhai
//! script (see [`crate::script::user`]). Each command is offered as `user.<id>` in the command
//! registry. Unknown values of the enumerations fall back to their defaults,
//! and unknown keys and kinds are kept when the file is saved again.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// What a user command does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UserCommandKind {
    /// Runs an external program.
    #[default]
    Program,
    /// Runs a Rhai script ([`UserCommandConfig::script`]).
    Script,
    /// A kind written by a newer version of lcmd; kept as it is.
    Other(String),
}

impl UserCommandKind {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Program => "program",
            Self::Script => "script",
            Self::Other(name) => name,
        }
    }
}

impl Serialize for UserCommandKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for UserCommandKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(match name.as_str() {
            "program" => Self::Program,
            "script" => Self::Script,
            _ => Self::Other(name),
        })
    }
}

/// The folder a program starts in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkingFolder {
    /// The folder of the other panel.
    OtherPanel,
    /// The folder in [`UserCommandConfig::folder`].
    Path,
    /// The folder of the active panel (also the fallback for unknown values).
    #[default]
    #[serde(other)]
    ActivePanel,
}

impl WorkingFolder {
    pub const ALL: [Self; 3] = [Self::ActivePanel, Self::OtherPanel, Self::Path];
}

/// Where a program runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// In the embedded terminal; an external terminal where there is none.
    EmbeddedTerminal,
    /// In a new window of the external terminal.
    ExternalTerminal,
    /// As an independent process without a window (also the fallback for
    /// unknown values).
    #[default]
    #[serde(other)]
    Background,
}

impl RunMode {
    pub const ALL: [Self; 3] = [
        Self::Background,
        Self::EmbeddedTerminal,
        Self::ExternalTerminal,
    ];
}

/// One user command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserCommandConfig {
    /// The part of the command id after `user.`: letters, digits, `.`, `-`
    /// and `_`; unique.
    pub id: String,
    /// Shown in the palette, menus and tooltips; the id when empty.
    pub title: String,
    /// Icon name; a default when empty.
    pub icon: String,
    /// Category in the palette and the editors; "User commands" when empty.
    pub category: String,
    pub kind: UserCommandKind,
    /// The program: a name looked up in `PATH` or a path. In shell mode the
    /// text goes into the shell line as typed.
    pub program: String,
    /// Argument templates, one per argument (placeholders in braces).
    pub arguments: Vec<String>,
    /// The Rhai script of a `script` command (the text itself).
    pub script: String,
    pub working_folder: WorkingFolder,
    /// The folder for [`WorkingFolder::Path`].
    pub folder: String,
    pub run: RunMode,
    /// Wait for the program and show its output (background runs only).
    pub show_output: bool,
    /// Reload both panels when the program ends.
    pub refresh_after: bool,
    /// Ask before running.
    pub confirm: bool,
    /// Run through the user's shell, each argument quoted.
    pub shell: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for UserCommandConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            icon: String::new(),
            category: String::new(),
            kind: UserCommandKind::Program,
            program: String::new(),
            arguments: Vec::new(),
            script: String::new(),
            working_folder: WorkingFolder::ActivePanel,
            folder: String::new(),
            run: RunMode::Background,
            show_output: false,
            refresh_after: true,
            confirm: false,
            shell: false,
            extra: BTreeMap::new(),
        }
    }
}

impl UserCommandConfig {
    /// The id in the command registry.
    #[must_use]
    pub fn command_id(&self) -> String {
        format!("user.{}", self.id)
    }

    /// The title shown for the command.
    #[must_use]
    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            &self.id
        } else {
            &self.title
        }
    }

    /// The command as a registry entry.
    #[must_use]
    pub fn dynamic_command(&self) -> crate::DynamicCommand {
        crate::DynamicCommand::new(self.command_id(), self.display_title())
            .with_icon(self.icon.trim())
            .with_category(self.category.trim())
    }
}

/// The problems of a list of user commands, one entry per command that has
/// one, as `(index, problem)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserCommandProblem {
    /// The id is empty or has characters other than letters, digits, `.`, `-`, `_`.
    BadId,
    /// An earlier command has the same id.
    DuplicateId,
    /// A program command without a program.
    NoProgram,
    /// "Chosen path" without a path.
    NoFolder,
    /// A template that does not parse (argument number from 1, the reason).
    Template { argument: usize, reason: String },
    /// A script command without a script.
    NoScript,
    /// A script that does not compile (the message names the line).
    Script(String),
}

impl fmt::Display for UserCommandProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadId => formatter.write_str("invalid id"),
            Self::DuplicateId => formatter.write_str("duplicate id"),
            Self::NoProgram => formatter.write_str("no program"),
            Self::NoFolder => formatter.write_str("no folder"),
            Self::Template { argument, reason } => {
                write!(formatter, "argument {argument}: {reason}")
            }
            Self::NoScript => formatter.write_str("no script"),
            Self::Script(reason) => formatter.write_str(reason),
        }
    }
}

/// An id for a command called `title`: its letters and digits in lower case,
/// other runs of characters as one `-`, made unique with `-2`, `-3`, … when
/// `taken` says the name is used. `command` when the title has no letters.
#[must_use]
pub fn suggest_user_command_id(title: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut id = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let id = id.trim_end_matches('-').to_owned();
    let base = if id.is_empty() {
        "command".to_owned()
    } else {
        id
    };
    if !taken(&base) {
        return base;
    }
    (2..=u32::MAX)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or(base)
}

/// The first problem of each command of `commands` that cannot be used.
#[must_use]
pub fn check_user_commands(commands: &[UserCommandConfig]) -> Vec<(usize, UserCommandProblem)> {
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (index, command) in commands.iter().enumerate() {
        let problem = if !crate::is_dynamic_id(&command.command_id()) {
            Some(UserCommandProblem::BadId)
        } else if !seen.insert(command.id.clone()) {
            Some(UserCommandProblem::DuplicateId)
        } else if command.kind == UserCommandKind::Program {
            crate::user_program::UserProgram::compile(command).err()
        } else if command.kind == UserCommandKind::Script {
            check_script(command)
        } else {
            None
        };
        problems.extend(problem.map(|problem| (index, problem)));
    }
    problems
}

fn check_script(command: &UserCommandConfig) -> Option<UserCommandProblem> {
    if command.script.trim().is_empty() {
        return Some(UserCommandProblem::NoScript);
    }
    if command.working_folder == WorkingFolder::Path && command.folder.trim().is_empty() {
        return Some(UserCommandProblem::NoFolder);
    }
    crate::script::user::UserScript::compile(&command.script)
        .err()
        .map(|error| UserCommandProblem::Script(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    #[test]
    fn defaults_and_round_trip_keep_unknown_values() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.user_commands, []);
        let config: Config = toml::from_str(
            r#"
            [[user_commands]]
            id = "diff"
            title = "Compare"
            icon = "edit-find-symbolic"
            category = "Tools"
            program = "meld"
            arguments = ["{path}", "{other_path}"]
            working_folder = "other_panel"
            run = "external_terminal"
            show_output = true
            confirm = true
            shell = true
            future = 1

            [[user_commands]]
            id = "plain"
            kind = "wasm"
            working_folder = "sideways"
            run = "elsewhere"
            "#,
        )
        .unwrap();
        let [diff, plain] = config.user_commands.as_slice() else {
            panic!("two commands");
        };
        assert_eq!(diff.kind, UserCommandKind::Program);
        assert_eq!(diff.working_folder, WorkingFolder::OtherPanel);
        assert_eq!(diff.run, RunMode::ExternalTerminal);
        assert_eq!(diff.arguments, ["{path}", "{other_path}"]);
        assert!(diff.show_output && diff.confirm && diff.shell && diff.refresh_after);
        assert_eq!(plain.kind, UserCommandKind::Other("wasm".to_owned()));
        assert_eq!(plain.working_folder, WorkingFolder::ActivePanel);
        assert_eq!(plain.run, RunMode::Background);
        assert!(!plain.show_output && plain.refresh_after);

        let text = toml::to_string(&config).unwrap();
        let reloaded: Config = toml::from_str(&text).unwrap();
        assert_eq!(reloaded.user_commands, config.user_commands);
        assert!(reloaded.user_commands[0].extra.contains_key("future"));
        assert!(text.contains("kind = \"wasm\""));
    }

    #[test]
    fn script_commands_keep_their_script_and_are_checked() {
        let config: Config = toml::from_str(
            "[[user_commands]]\nid = \"s\"\nkind = \"script\"\nscript = \"\"\"\nmark(files)\n\"\"\"\n",
        )
        .unwrap();
        let command = &config.user_commands[0];
        assert_eq!(command.kind, UserCommandKind::Script);
        assert_eq!(command.script, "mark(files)\n");
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("kind = \"script\""));
        let reloaded: Config = toml::from_str(&text).unwrap();
        assert_eq!(reloaded.user_commands, config.user_commands);
        assert_eq!(check_user_commands(&config.user_commands), []);

        let script = |id: &str, text: &str| UserCommandConfig {
            id: id.to_owned(),
            kind: UserCommandKind::Script,
            script: text.to_owned(),
            ..UserCommandConfig::default()
        };
        let problems = check_user_commands(&[
            script("empty", "  \n"),
            script("broken", "let x = 1;\nlet y = ;"),
            script("unknown", "nosuchvariable"),
        ]);
        assert_eq!(problems[0], (0, UserCommandProblem::NoScript));
        let UserCommandProblem::Script(reason) = &problems[1].1 else {
            panic!("{problems:?}");
        };
        assert!(reason.contains("line 2"), "{reason}");
        assert!(matches!(problems[2].1, UserCommandProblem::Script(_)));
    }

    #[test]
    fn suggested_ids_are_plain_and_unique() {
        let none = |_: &str| false;
        assert_eq!(
            suggest_user_command_id("Open in Meld", none),
            "open-in-meld"
        );
        assert_eq!(suggest_user_command_id("  --Ünï  code!! ", none), "n-code");
        assert_eq!(suggest_user_command_id("???", none), "command");
        let used = ["x", "x-2"];
        assert_eq!(suggest_user_command_id("X", |id| used.contains(&id)), "x-3");
        assert!(crate::is_dynamic_id(&format!(
            "user.{}",
            suggest_user_command_id("A.b_c", none)
        )));
    }

    #[test]
    fn the_setting_lives_in_settings_toml() {
        assert_eq!(
            crate::config::file_for(&["user_commands"]),
            crate::ConfigFile::Settings
        );
    }

    #[test]
    fn problems_are_reported_per_command() {
        let command = |id: &str, program: &str, arguments: &[&str]| UserCommandConfig {
            id: id.to_owned(),
            program: program.to_owned(),
            arguments: arguments.iter().map(|a| (*a).to_owned()).collect(),
            ..UserCommandConfig::default()
        };
        let list = [
            command("ok", "ls", &["{path}"]),
            command("ok", "ls", &[]),
            command("bad id", "ls", &[]),
            command("", "ls", &[]),
            command("none", "", &[]),
            command("typo", "ls", &["{pth}"]),
            command("text", "ls", &["a{marked}"]),
        ];
        let problems = check_user_commands(&list);
        let indexes: Vec<_> = problems.iter().map(|(index, _)| *index).collect();
        assert_eq!(indexes, [1, 2, 3, 4, 5, 6]);
        assert_eq!(problems[0].1, UserCommandProblem::DuplicateId);
        assert_eq!(problems[1].1, UserCommandProblem::BadId);
        assert_eq!(problems[3].1, UserCommandProblem::NoProgram);
        assert!(matches!(
            problems[4].1,
            UserCommandProblem::Template { argument: 1, .. }
        ));
    }
}
