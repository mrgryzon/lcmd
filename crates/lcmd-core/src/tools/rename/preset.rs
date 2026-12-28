//! Named rename presets and user scripts, persisted in the configuration
//! (`[rename]`).
//!
//! A preset stores a whole [`RenamePipeline`] (every step with its masks, counter,
//! search and replace and case, and the script). A script is saved under a name and
//! may be referenced by presets (`script_name`) or stored inline in the preset.
//! `<Default>` ([`DEFAULT_PRESET_NAME`]) is not stored: it is
//! [`RenamePipeline::default`], the pipeline that changes nothing.

use crate::i18n::Fill;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::pipeline::RenamePipeline;
use super::{ExtensionMode, RenameCase, RenameCounter, RenameSpec, SearchReplace};

/// The name of the built-in preset that changes nothing; it cannot be saved over or
/// deleted.
pub const DEFAULT_PRESET_NAME: &str = "<Default>";

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum PresetError {
    #[error("{}", crate::i18n::gettext("the name cannot be empty"))]
    EmptyName,
    #[error("{}", crate::i18n::gettext("\"{name}\" is reserved for the built-in preset").fill(&[("name", &DEFAULT_PRESET_NAME)]))]
    Reserved,
    #[error("{}", crate::i18n::gettext("there is no preset named \"{name}\"").fill(&[("name", .0)]))]
    UnknownPreset(String),
    #[error("{}", crate::i18n::gettext("there is no saved script named \"{name}\"").fill(&[("name", .0)]))]
    UnknownScript(String),
}

/// One step of a saved preset (see [`RenameSpec`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenameStepConfig {
    pub mask: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension_mask: Option<String>,
    pub extension_mode: ExtensionMode,
    pub counter_start: i64,
    pub counter_step: i64,
    pub counter_digits: usize,
    /// `None`: no search and replace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    pub replace: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub substitute: bool,
    /// Replace only the first match ("1x"); absent in older presets.
    pub first_only: bool,
    pub search_extension: bool,
    pub case: RenameCase,
}

impl Default for RenameStepConfig {
    fn default() -> Self {
        Self::from(&RenameSpec::default())
    }
}

impl From<&RenameSpec> for RenameStepConfig {
    fn from(spec: &RenameSpec) -> Self {
        let rule = spec.search_replace.as_ref();
        Self {
            mask: spec.mask.clone(),
            extension_mask: spec.extension_mask.clone(),
            extension_mode: spec.extension_mode,
            counter_start: spec.counter.start,
            counter_step: spec.counter.step,
            counter_digits: spec.counter.digits,
            search: rule.map(|rule| rule.search.clone()),
            replace: rule.map(|rule| rule.replace.clone()).unwrap_or_default(),
            regex: rule.is_some_and(|rule| rule.regex),
            case_sensitive: rule.is_some_and(|rule| rule.case_sensitive),
            substitute: spec.substitute,
            first_only: spec.first_only,
            search_extension: spec.search_extension,
            case: spec.case,
        }
    }
}

impl From<&RenameStepConfig> for RenameSpec {
    fn from(step: &RenameStepConfig) -> Self {
        Self {
            mask: step.mask.clone(),
            extension_mask: step.extension_mask.clone(),
            counter: RenameCounter {
                start: step.counter_start,
                step: step.counter_step,
                digits: step.counter_digits,
            },
            search_replace: step.search.as_ref().map(|search| SearchReplace {
                search: search.clone(),
                replace: step.replace.clone(),
                regex: step.regex,
                case_sensitive: step.case_sensitive,
            }),
            case: step.case,
            extension_mode: step.extension_mode,
            search_extension: step.search_extension,
            substitute: step.substitute,
            first_only: step.first_only,
        }
    }
}

/// A named rename preset (`[[rename.presets]]`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenamePreset {
    pub name: String,
    pub steps: Vec<RenameStepConfig>,
    /// Inline script source (used when `script_name` is not set).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Name of a saved script (`[[rename.scripts]]`); wins over `script`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_name: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// A named rename script (`[[rename.scripts]]`), Rhai source.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenameScript {
    pub name: String,
    pub source: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// The `[rename]` section of the configuration: saved presets and scripts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenameConfig {
    pub presets: Vec<RenamePreset>,
    pub scripts: Vec<RenameScript>,
}

fn checked(name: &str) -> Result<&str, PresetError> {
    let name = name.trim();
    if name.is_empty() {
        Err(PresetError::EmptyName)
    } else {
        Ok(name)
    }
}

impl RenameConfig {
    /// The saved preset names in saved order (the UI lists [`DEFAULT_PRESET_NAME`]
    /// before them).
    pub fn preset_names(&self) -> Vec<&str> {
        self.presets
            .iter()
            .map(|preset| preset.name.as_str())
            .collect()
    }

    /// Saves `pipeline` as `name`, replacing a preset of that name. With
    /// `script_name` the preset refers to that saved script (the pipeline's own script
    /// text is not stored); otherwise the script text is stored in the preset.
    ///
    /// # Errors
    /// An empty or reserved name, or a `script_name` that is not saved.
    pub fn save_preset(
        &mut self,
        name: &str,
        pipeline: &RenamePipeline,
        script_name: Option<&str>,
    ) -> Result<(), PresetError> {
        let name = checked(name)?;
        if name == DEFAULT_PRESET_NAME {
            return Err(PresetError::Reserved);
        }
        let script_name = script_name.map(str::trim).filter(|name| !name.is_empty());
        if let Some(script_name) = script_name
            && self.script(script_name).is_none()
        {
            return Err(PresetError::UnknownScript(script_name.to_owned()));
        }
        let mut preset = RenamePreset {
            name: name.to_owned(),
            steps: pipeline.steps.iter().map(RenameStepConfig::from).collect(),
            script: if script_name.is_some() {
                None
            } else {
                pipeline
                    .script
                    .clone()
                    .filter(|script| !script.trim().is_empty())
            },
            script_name: script_name.map(str::to_owned),
            extra: BTreeMap::new(),
        };
        match self.presets.iter_mut().find(|preset| preset.name == name) {
            Some(existing) => {
                preset.extra = std::mem::take(&mut existing.extra);
                *existing = preset;
            }
            None => self.presets.push(preset),
        }
        Ok(())
    }

    /// The pipeline saved as `name`; [`DEFAULT_PRESET_NAME`] gives
    /// [`RenamePipeline::default`].
    ///
    /// # Errors
    /// An unknown preset, or one that refers to a script that was deleted.
    pub fn load_preset(&self, name: &str) -> Result<RenamePipeline, PresetError> {
        let name = name.trim();
        if name == DEFAULT_PRESET_NAME {
            return Ok(RenamePipeline::default());
        }
        let preset = self
            .presets
            .iter()
            .find(|preset| preset.name == name)
            .ok_or_else(|| PresetError::UnknownPreset(name.to_owned()))?;
        let script = match &preset.script_name {
            Some(script_name) => Some(
                self.script(script_name)
                    .ok_or_else(|| PresetError::UnknownScript(script_name.clone()))?
                    .to_owned(),
            ),
            None => preset.script.clone(),
        };
        Ok(RenamePipeline {
            steps: preset.steps.iter().map(RenameSpec::from).collect(),
            script,
        })
    }

    /// Turns the name masks saved by older versions (in the session's dialog
    /// histories) into presets of one step each, named after the mask. Masks that
    /// are blank, reserved or already have a preset of that name are skipped, so
    /// importing twice changes nothing. Returns how many presets were added.
    pub fn import_masks(&mut self, masks: &[String]) -> usize {
        let mut added = 0;
        for mask in masks {
            let name = mask.trim();
            if name.is_empty()
                || name == DEFAULT_PRESET_NAME
                || self.presets.iter().any(|preset| preset.name == name)
            {
                continue;
            }
            let pipeline = RenamePipeline::single(RenameSpec {
                mask: mask.clone(),
                ..RenameSpec::default()
            });
            if self.save_preset(name, &pipeline, None).is_ok() {
                added += 1;
            }
        }
        added
    }

    /// Deletes a preset; false when there is none of that name.
    pub fn delete_preset(&mut self, name: &str) -> bool {
        let name = name.trim();
        let before = self.presets.len();
        self.presets.retain(|preset| preset.name != name);
        self.presets.len() != before
    }

    /// The saved script names in saved order.
    pub fn script_names(&self) -> Vec<&str> {
        self.scripts
            .iter()
            .map(|script| script.name.as_str())
            .collect()
    }

    /// The source of the saved script `name`.
    pub fn script(&self, name: &str) -> Option<&str> {
        let name = name.trim();
        self.scripts
            .iter()
            .find(|script| script.name == name)
            .map(|script| script.source.as_str())
    }

    /// Saves a script under `name`, replacing one of that name.
    ///
    /// # Errors
    /// An empty name.
    pub fn save_script(&mut self, name: &str, source: &str) -> Result<(), PresetError> {
        let name = checked(name)?;
        match self.scripts.iter_mut().find(|script| script.name == name) {
            Some(existing) => source.clone_into(&mut existing.source),
            None => self.scripts.push(RenameScript {
                name: name.to_owned(),
                source: source.to_owned(),
                extra: BTreeMap::new(),
            }),
        }
        Ok(())
    }

    /// Deletes a saved script; false when there is none of that name. Presets that
    /// refer to it fail to load until they are saved again; see
    /// [`Self::presets_using_script`].
    pub fn delete_script(&mut self, name: &str) -> bool {
        let name = name.trim();
        let before = self.scripts.len();
        self.scripts.retain(|script| script.name != name);
        self.scripts.len() != before
    }

    /// The presets that refer to the saved script `name`.
    pub fn presets_using_script(&self, name: &str) -> Vec<&str> {
        let name = name.trim();
        self.presets
            .iter()
            .filter(|preset| preset.script_name.as_deref() == Some(name))
            .map(|preset| preset.name.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn pipeline() -> RenamePipeline {
        RenamePipeline {
            steps: vec![
                RenameSpec {
                    mask: "[N]_[C]".into(),
                    extension_mask: Some("[E]".into()),
                    counter: RenameCounter {
                        start: 7,
                        step: -2,
                        digits: 4,
                    },
                    search_replace: Some(SearchReplace {
                        search: "a|b".into(),
                        replace: "1|2".into(),
                        regex: false,
                        case_sensitive: true,
                    }),
                    case: RenameCase::Title,
                    extension_mode: ExtensionMode::Rename,
                    search_extension: true,
                    substitute: false,
                    first_only: true,
                },
                RenameSpec {
                    search_replace: Some(SearchReplace {
                        search: String::new(),
                        replace: "all".into(),
                        regex: true,
                        case_sensitive: false,
                    }),
                    substitute: true,
                    ..RenameSpec::default()
                },
            ],
            script: Some("name.to_upper()".into()),
        }
    }

    #[test]
    fn presets_save_load_replace_and_delete() {
        let mut config = RenameConfig::default();
        assert_eq!(config.preset_names(), [] as [&str; 0]);
        config.save_preset(" Photos ", &pipeline(), None).unwrap();
        assert_eq!(config.preset_names(), ["Photos"]);
        assert_eq!(config.load_preset("Photos").unwrap(), pipeline());
        let changed = RenamePipeline::default();
        config.save_preset("Photos", &changed, None).unwrap();
        config.save_preset("Other", &pipeline(), None).unwrap();
        assert_eq!(config.preset_names(), ["Photos", "Other"]);
        assert_eq!(config.load_preset("Photos").unwrap(), changed);
        assert!(config.delete_preset("Photos"));
        assert!(!config.delete_preset("Photos"));
        assert_eq!(
            config.load_preset("Photos"),
            Err(PresetError::UnknownPreset("Photos".into()))
        );
    }

    #[test]
    fn default_preset_is_built_in() {
        let mut config = RenameConfig::default();
        assert_eq!(
            config.load_preset(DEFAULT_PRESET_NAME).unwrap(),
            RenamePipeline::default()
        );
        assert_eq!(
            config.save_preset("<Default>", &pipeline(), None),
            Err(PresetError::Reserved)
        );
        assert_eq!(
            config.save_preset("  ", &pipeline(), None),
            Err(PresetError::EmptyName)
        );
        assert!(!config.delete_preset(DEFAULT_PRESET_NAME));
    }

    #[test]
    fn scripts_save_load_and_delete() {
        let mut config = RenameConfig::default();
        config.save_script("upper", "name.to_upper()").unwrap();
        config.save_script("lower", "name.to_lower()").unwrap();
        config
            .save_script("upper", "name.to_upper() + \"!\"")
            .unwrap();
        assert_eq!(config.script_names(), ["upper", "lower"]);
        assert_eq!(config.script("upper"), Some("name.to_upper() + \"!\""));
        assert_eq!(config.save_script("", "x"), Err(PresetError::EmptyName));
        assert!(config.delete_script("lower"));
        assert!(!config.delete_script("lower"));
        assert_eq!(config.script("lower"), None);
    }

    #[test]
    fn presets_can_refer_to_saved_scripts() {
        let mut config = RenameConfig::default();
        assert_eq!(
            config.save_preset("p", &pipeline(), Some("missing")),
            Err(PresetError::UnknownScript("missing".into()))
        );
        config.save_script("shout", "name.to_upper()").unwrap();
        config.save_preset("p", &pipeline(), Some("shout")).unwrap();
        assert_eq!(config.presets[0].script, None);
        assert_eq!(config.presets_using_script("shout"), ["p"]);
        assert_eq!(config.load_preset("p").unwrap(), pipeline());
        // Editing the script changes what the preset loads.
        config.save_script("shout", "name + \"?\"").unwrap();
        assert_eq!(
            config.load_preset("p").unwrap().script.as_deref(),
            Some("name + \"?\"")
        );
        config.delete_script("shout");
        assert_eq!(
            config.load_preset("p"),
            Err(PresetError::UnknownScript("shout".into()))
        );
    }

    #[test]
    fn config_round_trips_through_toml_with_defaults() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.rename, RenameConfig::default());
        let mut config = Config::default();
        config.rename.save_script("s", "name").unwrap();
        config.rename.save_preset("p", &pipeline(), None).unwrap();
        config
            .rename
            .save_preset("q", &pipeline(), Some("s"))
            .unwrap();
        let text = toml::to_string(&config).unwrap();
        let reloaded: Config = toml::from_str(&text).unwrap();
        assert_eq!(reloaded.rename, config.rename);
        assert_eq!(reloaded.rename.load_preset("p").unwrap(), pipeline());
    }

    #[test]
    fn unknown_and_missing_fields_fall_back_to_defaults() {
        let config: Config = toml::from_str(
            r#"
            [[rename.presets]]
            name = "old"
            future = 1

            [[rename.presets.steps]]
            mask = "x[N]"
            case = "sideways"
            extension_mode = "whatever"
            search = "a"

            [[rename.scripts]]
            name = "empty"
            "#,
        )
        .unwrap();
        let pipeline = config.rename.load_preset("old").unwrap();
        assert_eq!(pipeline.steps.len(), 1);
        let step = &pipeline.steps[0];
        assert_eq!(step.mask, "x[N]");
        assert_eq!(step.case, RenameCase::Keep);
        assert_eq!(step.extension_mode, ExtensionMode::Preserve);
        assert_eq!(step.counter, RenameCounter::default());
        assert_eq!(step.search_replace.as_ref().unwrap().search, "a");
        assert!(config.rename.presets[0].extra.contains_key("future"));
        assert_eq!(config.rename.script("empty"), Some(""));
    }

    #[test]
    fn presets_without_first_only_still_load() {
        let step: RenameStepConfig =
            toml::from_str("mask = \"[N]\"\nsearch = \"a\"").expect("parses");
        assert!(!step.first_only);
        assert!(!RenameSpec::from(&step).first_only);
    }

    #[test]
    fn old_masks_become_presets_once() {
        let masks = [
            "photo_[C]".to_owned(),
            "[N]_x".to_owned(),
            "photo_[C]".to_owned(),
        ];
        let mut config = RenameConfig::default();
        assert_eq!(config.import_masks(&masks), 2);
        assert_eq!(config.preset_names(), ["photo_[C]", "[N]_x"]);
        let pipeline = config.load_preset("[N]_x").expect("loads");
        assert_eq!(pipeline.steps.len(), 1);
        assert_eq!(pipeline.steps[0].mask, "[N]_x");
        assert_eq!(config.import_masks(&masks), 0);
        assert_eq!(config.presets.len(), 2);
    }
}
