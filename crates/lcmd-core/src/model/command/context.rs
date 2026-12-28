use std::fmt;

use super::{KeyBinding, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputContext {
    Panel,
    Dialog,
    TextField,
}

impl InputContext {
    fn as_str(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::Dialog => "dialog",
            Self::TextField => "text-field",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "panel" => Some(Self::Panel),
            "dialog" => Some(Self::Dialog),
            "text-field" => Some(Self::TextField),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accelerator {
    pub modifiers: Modifiers,
    pub key: String,
}

impl Accelerator {
    pub fn parse(input: &str) -> Result<Self, KeymapError> {
        let mut rest = input.trim();
        let mut modifiers = Modifiers::default();
        let mut super_spelling: Option<&str> = None;
        while let Some(after_open) = rest.strip_prefix('<') {
            let Some((modifier, after_close)) = after_open.split_once('>') else {
                return Err(KeymapError::InvalidAccelerator(input.to_owned()));
            };
            let bit = match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "primary" => Modifiers::CTRL,
                "alt" | "mod1" => Modifiers::ALT,
                "shift" => Modifiers::SHIFT,
                // Meta and Hyper are aliases of Super: GTK reports the Windows
                // key as Super (often together with Meta), and a binding must
                // not depend on which of them the keyboard layout adds.
                "super" | "meta" | "hyper" | "win" => Modifiers::SUPER,
                _ => return Err(KeymapError::UnknownModifier(modifier.to_owned())),
            };
            let alias = bit == Modifiers::SUPER
                && super_spelling.is_some_and(|s| !s.eq_ignore_ascii_case(modifier));
            if alias {
                rest = after_close;
                continue;
            }
            if bit == Modifiers::SUPER {
                super_spelling = Some(modifier);
            }
            if modifiers.contains(bit) {
                return Err(KeymapError::DuplicateModifier(modifier.to_owned()));
            }
            modifiers.insert(bit);
            rest = after_close;
        }

        if rest.is_empty()
            || rest.chars().any(char::is_whitespace)
            || rest.contains(['<', '>'])
            || !is_valid_key_name(rest)
        {
            return Err(KeymapError::InvalidAccelerator(input.to_owned()));
        }
        let mut key = rest.to_owned();
        if key.chars().count() == 1 {
            if key.chars().next().is_some_and(char::is_uppercase) {
                modifiers.insert(Modifiers::SHIFT);
            }
            key = key.to_lowercase();
        } else {
            key = canonical_key_name(&key);
        }
        Ok(Self { modifiers, key })
    }
}

fn canonical_key_name(key: &str) -> String {
    let lowercase = key.to_ascii_lowercase();
    if let Some(number) = lowercase.strip_prefix('f') {
        return format!("F{number}");
    }
    if let Some(keypad_key) = lowercase.strip_prefix("kp_") {
        let canonical = match keypad_key {
            "add" => "Add",
            "subtract" => "Subtract",
            "multiply" => "Multiply",
            "divide" => "Divide",
            "decimal" => "Decimal",
            "enter" => "Enter",
            "page_up" => "Page_Up",
            "page_down" => "Page_Down",
            other => other,
        };
        return format!("KP_{canonical}");
    }
    match lowercase.as_str() {
        "backspace" | "back_space" => "BackSpace".to_owned(),
        "pageup" | "page_up" => "Page_Up".to_owned(),
        "pagedown" | "page_down" => "Page_Down".to_owned(),
        "linefeed" => "Linefeed".to_owned(),
        "scroll_lock" => "Scroll_Lock".to_owned(),
        "mode_switch" => "Mode_switch".to_owned(),
        "num_lock" => "Num_Lock".to_owned(),
        "left" => "Left".to_owned(),
        "right" => "Right".to_owned(),
        "up" => "Up".to_owned(),
        "down" => "Down".to_owned(),
        "return" => "Return".to_owned(),
        "tab" => "Tab".to_owned(),
        "escape" => "Escape".to_owned(),
        "delete" => "Delete".to_owned(),
        "insert" => "Insert".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "begin" => "Begin".to_owned(),
        "space" => "space".to_owned(),
        "grave" => "grave".to_owned(),
        "backslash" => "Backslash".to_owned(),
        "plus" => "plus".to_owned(),
        "minus" => "minus".to_owned(),
        "question" => "question".to_owned(),
        "slash" => "slash".to_owned(),
        _ => key.to_owned(),
    }
}

fn is_valid_key_name(key: &str) -> bool {
    if key.chars().count() == 1 {
        return key
            .chars()
            .next()
            .is_some_and(|character| !character.is_control());
    }

    let key = key.to_ascii_lowercase();
    if let Some(number) = key
        .strip_prefix('f')
        .and_then(|value| value.parse::<u8>().ok())
    {
        return (1..=35).contains(&number);
    }
    if key.starts_with("xf86") {
        return key.len() > 4;
    }
    if let Some(keypad_key) = key.strip_prefix("kp_") {
        return matches!(
            keypad_key,
            "0" | "1"
                | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "add"
                | "subtract"
                | "multiply"
                | "divide"
                | "decimal"
                | "enter"
                | "home"
                | "end"
                | "left"
                | "right"
                | "up"
                | "down"
                | "page_up"
                | "page_down"
                | "insert"
                | "delete"
                | "begin"
        );
    }
    matches!(
        key.as_str(),
        "backspace"
            | "tab"
            | "linefeed"
            | "clear"
            | "return"
            | "pause"
            | "scroll_lock"
            | "escape"
            | "home"
            | "left"
            | "up"
            | "right"
            | "down"
            | "page_up"
            | "page_down"
            | "end"
            | "begin"
            | "select"
            | "print"
            | "execute"
            | "insert"
            | "undo"
            | "redo"
            | "menu"
            | "find"
            | "cancel"
            | "help"
            | "break"
            | "mode_switch"
            | "num_lock"
            | "delete"
            | "space"
            | "grave"
            | "backslash"
            | "plus"
            | "minus"
            | "question"
            | "slash"
            | "comma"
            | "period"
            | "semicolon"
            | "apostrophe"
            | "equal"
            | "bracketleft"
            | "bracketright"
    )
}

impl fmt::Display for Accelerator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.contains(Modifiers::CTRL) {
            formatter.write_str("<Ctrl>")?;
        }
        if self.modifiers.contains(Modifiers::ALT) {
            formatter.write_str("<Alt>")?;
        }
        if self.modifiers.contains(Modifiers::SHIFT) {
            formatter.write_str("<Shift>")?;
        }
        if self.modifiers.contains(Modifiers::SUPER) {
            formatter.write_str("<Super>")?;
        }
        formatter.write_str(&self.key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeymapError {
    InvalidAccelerator(String),
    UnknownModifier(String),
    DuplicateModifier(String),
    Conflict {
        context: InputContext,
        accelerator: String,
        existing_command: String,
    },
    InvalidSerialization(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keymap {
    bindings: Vec<KeyBinding>,
}

impl Keymap {
    pub fn bindings(&self) -> &[KeyBinding] {
        &self.bindings
    }

    pub fn bind(
        &mut self,
        context: InputContext,
        accelerator: &str,
        command: impl Into<String>,
    ) -> Result<(), KeymapError> {
        let accelerator = Accelerator::parse(accelerator)?;
        let command = command.into();
        if let Some(existing) = self
            .bindings
            .iter()
            .find(|binding| binding.context == context && binding.accelerator == accelerator)
        {
            if existing.command != command {
                return Err(KeymapError::Conflict {
                    context,
                    accelerator: accelerator.to_string(),
                    existing_command: existing.command.clone(),
                });
            }
            return Ok(());
        }
        self.bindings.push(KeyBinding {
            context,
            accelerator,
            command,
        });
        Ok(())
    }

    pub fn command_for(&self, context: InputContext, accelerator: &str) -> Option<&str> {
        let parsed = Accelerator::parse(accelerator).ok()?;
        self.bindings
            .iter()
            .find(|binding| binding.context == context && binding.accelerator == parsed)
            .map(|binding| binding.command.as_str())
    }

    pub fn to_text(&self) -> String {
        let mut output = String::from("lcmd-keymap-v1\n");
        for binding in &self.bindings {
            output.push_str(binding.context.as_str());
            output.push('\t');
            output.push_str(&escape(&binding.accelerator.to_string()));
            output.push('\t');
            output.push_str(&escape(&binding.command));
            output.push('\n');
        }
        output
    }

    pub fn from_text(input: &str) -> Result<Self, KeymapError> {
        let mut lines = input.lines();
        if lines.next() != Some("lcmd-keymap-v1") {
            return Err(KeymapError::InvalidSerialization(
                "missing or unsupported version header".to_owned(),
            ));
        }
        let mut keymap = Self::default();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let mut fields = line.split('\t');
            let context = fields
                .next()
                .and_then(InputContext::parse)
                .ok_or_else(|| KeymapError::InvalidSerialization(line.to_owned()))?;
            let accelerator = fields
                .next()
                .map(unescape)
                .transpose()?
                .ok_or_else(|| KeymapError::InvalidSerialization(line.to_owned()))?;
            let command = fields
                .next()
                .map(unescape)
                .transpose()?
                .ok_or_else(|| KeymapError::InvalidSerialization(line.to_owned()))?;
            if fields.next().is_some() {
                return Err(KeymapError::InvalidSerialization(line.to_owned()));
            }
            keymap.bind(context, &accelerator, command)?;
        }
        Ok(keymap)
    }

    pub fn total_commander() -> Self {
        let mut map = Self::default();
        let defaults = [
            ("Tab", "panel.switch-active"),
            ("Return", "nav.open"),
            ("BackSpace", "nav.up"),
            ("<Alt>Left", "nav.back"),
            ("<Alt>Right", "nav.forward"),
            ("<Ctrl>t", "panel.new-tab"),
            ("<Ctrl>w", "panel.close-tab"),
            ("<Ctrl>u", "panel.swap"),
            ("<Ctrl>r", "panel.refresh"),
            ("<Ctrl>h", "panel.toggle-hidden"),
            ("<Ctrl>l", "nav.edit-path"),
            ("<Ctrl>f", "panel.filter"),
            ("F3", "file.view"),
            ("F4", "file.edit"),
            ("F5", "file.copy"),
            ("F6", "file.move"),
            ("<Shift>F6", "file.rename"),
            ("F7", "file.mkdir"),
            ("F8", "file.delete"),
            ("Delete", "file.delete"),
            ("<Shift>Delete", "file.delete-permanent"),
            ("Insert", "selection.toggle-and-next"),
            ("space", "selection.toggle"),
            ("<Ctrl>a", "selection.all"),
            ("<Ctrl>q", "panel.quick-view"),
            ("<Ctrl><Shift>q", "app.quit"),
            ("F9", "show.main-menu"),
            ("<Alt>F7", "file.search"),
            ("<Ctrl>m", "file.multi-rename"),
            ("<Alt>F5", "file.pack"),
            ("<Alt>F9", "file.unpack"),
            ("<Alt><Shift>F9", "file.test-archive"),
            ("<Alt>Return", "file.properties"),
            ("<Ctrl>F1", "panel.view-brief"),
            ("<Ctrl>F2", "panel.view-full"),
            ("<Ctrl>F3", "panel.sort-name"),
            ("<Ctrl>F4", "panel.sort-ext"),
            ("<Ctrl>F5", "panel.sort-date"),
            ("<Ctrl>F6", "panel.sort-size"),
            ("<Ctrl>Backslash", "nav.root"),
        ];
        for (accelerator, command) in defaults {
            let _ = map.bind(InputContext::Panel, accelerator, command);
        }
        map
    }
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
}

fn unescape(value: &str) -> Result<String, KeymapError> {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(character) = chars.next() {
        if character == '\\' {
            match chars.next() {
                Some('\\') => output.push('\\'),
                Some('t') => output.push('\t'),
                Some('n') => output.push('\n'),
                _ => {
                    return Err(KeymapError::InvalidSerialization(
                        "invalid escape sequence".to_owned(),
                    ));
                }
            }
        } else {
            output.push(character);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn super_meta_and_hyper_are_one_modifier() {
        for input in [
            "<Super>e",
            "<Meta>e",
            "<Hyper>e",
            "<Win>e",
            "<Super><Meta>e",
            "<Meta><Super><Hyper>e",
        ] {
            let parsed = Accelerator::parse(input).unwrap();
            assert_eq!(parsed.to_string(), "<Super>e", "{input}");
        }
        assert_eq!(
            Accelerator::parse("<Control><Super><Meta>Left")
                .unwrap()
                .to_string(),
            "<Ctrl><Super>Left"
        );
        assert_eq!(
            Accelerator::parse("<Super><Super>e"),
            Err(KeymapError::DuplicateModifier("Super".to_owned()))
        );
        let mut keymap = Keymap::default();
        keymap.bind(InputContext::Panel, "<Super>e", "a").unwrap();
        assert!(matches!(
            keymap.bind(InputContext::Panel, "<Meta><Super>e", "b"),
            Err(KeymapError::Conflict { .. })
        ));
        assert_eq!(
            keymap.command_for(InputContext::Panel, "<Hyper>e"),
            Some("a")
        );
    }

    #[test]
    fn accelerator_parser_normalizes_gtk_syntax() {
        let cases = [
            ("<Ctrl>t", "<Ctrl>t"),
            ("<Control><Shift>F5", "<Ctrl><Shift>F5"),
            ("<Alt>BackSpace", "<Alt>BackSpace"),
            ("<Primary>Page_Up", "<Ctrl>Page_Up"),
            ("<Control>question", "<Ctrl>question"),
            ("<Ctrl>Slash", "<Ctrl>slash"),
        ];
        for (input, expected) in cases {
            assert_eq!(Accelerator::parse(input).unwrap().to_string(), expected);
        }
        assert!(matches!(
            Accelerator::parse("<Ctrl>NotAKey"),
            Err(KeymapError::InvalidAccelerator(_))
        ));
    }

    #[test]
    fn conflicts_are_context_scoped() {
        let mut keymap = Keymap::default();
        keymap
            .bind(InputContext::Panel, "<Ctrl>t", "panel.new-tab")
            .unwrap();
        assert!(matches!(
            keymap.bind(InputContext::Panel, "<Control>t", "other"),
            Err(KeymapError::Conflict { .. })
        ));
        keymap
            .bind(InputContext::TextField, "<Ctrl>t", "text.insert")
            .unwrap();
    }

    #[test]
    fn serialization_round_trips_escaped_values() {
        let mut keymap = Keymap::default();
        keymap
            .bind(InputContext::Dialog, "<Ctrl>t", "dialog\tcommand\nline\\")
            .unwrap();
        let encoded = keymap.to_text();
        assert_eq!(Keymap::from_text(&encoded).unwrap(), keymap);
    }

    #[test]
    fn defaults_have_no_accelerator_conflicts() {
        let keymap = Keymap::total_commander();
        let decoded = Keymap::from_text(&keymap.to_text()).unwrap();
        assert_eq!(decoded, keymap);
        assert_eq!(
            keymap.command_for(InputContext::Panel, "BackSpace"),
            Some("nav.up")
        );
    }

    #[test]
    fn total_commander_menu_uses_f9_and_leaves_f10_free() {
        let keymap = Keymap::total_commander();
        assert_eq!(
            keymap.command_for(InputContext::Panel, "F9"),
            Some("show.main-menu")
        );
        assert_eq!(keymap.command_for(InputContext::Panel, "F10"), None);
    }
}
