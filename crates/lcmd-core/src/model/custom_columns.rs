//! Custom columns: columns whose cells are rendered from a Rhai template.
//!
//! They are defined in the config file (`[[custom_columns]]`, see
//! [`CustomColumnConfig`]) and shown by a view mode with the column id
//! `custom:<id>`. [`CustomColumns::build`] compiles the definitions once, when the
//! configuration is loaded or changes; rendering and sorting only evaluate the
//! compiled templates.
//!
//! The columns of e-mail messages ([`MESSAGE_COLUMNS`]) are built in and work
//! like these; a view mode shows them once they are added to it.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::Entry;
use crate::config::{ColumnAlign, ColumnConfig, CustomColumnConfig, ViewModeConfig};
use crate::n_;
use crate::optional_columns::is_usual_column;
use crate::plugin_fields::{self, messages};
use crate::script::{ScriptEngine, ScriptError, ScriptLimit, SortValue, Template};

/// Prefix of the id of a custom column in a view mode's `columns`.
pub const CUSTOM_COLUMN_PREFIX: &str = "custom:";

/// The built-in columns of e-mail messages, as a view mode lists them. Their
/// ids have a `:`, which that of a column of the user cannot have.
pub const MESSAGE_COLUMNS: [&str; 3] = [
    "custom:mail:sender",
    "custom:mail:subject",
    "custom:mail:date",
];

/// The id a view mode uses for the custom column `id`.
pub fn custom_column_view_id(id: &str) -> String {
    format!("{CUSTOM_COLUMN_PREFIX}{id}")
}

/// The custom column id of a view mode column id (`custom:owner` gives `owner`).
pub fn custom_column_id(view_id: &str) -> Option<&str> {
    view_id.strip_prefix(CUSTOM_COLUMN_PREFIX)
}

/// After this many files whose evaluation ran out of operations a column is not
/// evaluated any more: each costs milliseconds, too many for a big folder.
const RUNAWAY_LIMIT: u32 = 10;

/// One compiled custom column.
#[derive(Debug)]
pub struct CustomColumn {
    pub id: String,
    /// Header text (the id when the definition has no title).
    pub title: String,
    pub align: ColumnAlign,
    template: Result<Template, String>,
    plugin_keys: Vec<String>,
    field: Option<String>,
    builtin: bool,
    /// Evaluations stopped by the limit of operations.
    runaways: AtomicU32,
    reported: AtomicBool,
}

impl CustomColumn {
    /// Whether this is a column of lcmd itself, not of the configuration.
    pub fn is_builtin(&self) -> bool {
        self.builtin
    }

    /// The fields read from files that the template names
    /// ([`plugin_fields::keys_in`]): they are to be read before the cells are
    /// complete.
    pub fn plugin_keys(&self) -> &[String] {
        &self.plugin_keys
    }

    /// The field, when the template is just `{entry["plugin.…"]}`: the cell
    /// can then be written as the field's type says.
    pub fn plugin_field(&self) -> Option<&str> {
        self.field.as_deref()
    }

    /// Why the template does not compile, if it does not. Such a column renders
    /// empty cells.
    pub fn error(&self) -> Option<&str> {
        self.template.as_ref().err().map(String::as_str)
    }

    /// Whether the template ran out of operations for so many files that it is
    /// not evaluated any more (an endless loop): its cells stay empty until the
    /// columns are built again.
    pub fn gave_up(&self) -> bool {
        self.runaways.load(Ordering::Relaxed) >= RUNAWAY_LIMIT
    }

    /// `true` the first time it is asked after the column gave up: whoever gets
    /// it tells the user.
    pub fn take_report(&self) -> bool {
        self.gave_up() && !self.reported.swap(true, Ordering::Relaxed)
    }

    fn evaluate<T>(&self, evaluate: impl FnOnce(&Template) -> Result<T, ScriptError>) -> Option<T> {
        if self.gave_up() {
            return None;
        }
        match evaluate(self.template.as_ref().ok()?) {
            Ok(value) => Some(value),
            Err(error) => {
                if matches!(
                    error,
                    ScriptError::Limit {
                        limit: ScriptLimit::Operations,
                        ..
                    }
                ) {
                    self.runaways.fetch_add(1, Ordering::Relaxed);
                }
                None
            }
        }
    }

    /// The cell text of `entry`; empty when the template failed to compile or fails
    /// for this entry.
    pub fn render(&self, entry: &Arc<Entry>) -> String {
        self.evaluate(|template| template.render(entry))
            .unwrap_or_default()
    }

    /// The sort key of `entry`; the lowest one when the template fails.
    pub fn sort_value(&self, entry: &Arc<Entry>) -> SortValue {
        self.evaluate(|template| template.sort_value(entry))
            .unwrap_or_else(SortValue::empty)
    }
}

/// A definition that was ignored, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomColumnProblem {
    /// Position in the `custom_columns` list.
    pub index: usize,
    pub id: String,
    pub reason: String,
}

/// An id for a new column titled `title`: its letters and digits in lower case
/// with `-` between the words, or `column` when nothing is left, with a number
/// when `taken` says it is in use.
pub fn suggest_custom_column_id(title: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut base = String::new();
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    base.truncate(48);
    let base = match base.trim_end_matches('-') {
        "" => "column",
        base => base,
    };
    if !taken(base) {
        return base.to_owned();
    }
    let mut number = 2_u32;
    loop {
        let id = format!("{base}-{number}");
        if !taken(&id) {
            return id;
        }
        number += 1;
    }
}

/// Whether the view mode shows the column with the view id `column`.
pub fn view_shows_column(mode: &ViewModeConfig, column: &str) -> bool {
    mode.columns
        .iter()
        .any(|candidate| candidate.id == column && candidate.visible)
}

/// Shows the column `column` in the view mode, or hides it. A hidden column
/// stays in the configuration with its width. One that is added (again) goes
/// to the end; a usual column, which every view lists, stays in its place.
pub fn set_view_column(mode: &mut ViewModeConfig, column: &str, show: bool) {
    let index = mode.columns.iter().position(|c| c.id == column);
    let added = show && !is_usual_column(column) && !view_shows_column(mode, column);
    match index {
        Some(index) if added => {
            let mut entry = mode.columns.remove(index);
            entry.visible = true;
            mode.columns.retain(|c| c.id != column);
            mode.columns.push(entry);
        }
        Some(_) => {
            for candidate in mode.columns.iter_mut().filter(|c| c.id == column) {
                candidate.visible = show;
            }
        }
        None if show => mode.columns.push(ColumnConfig {
            id: column.to_owned(),
            ..ColumnConfig::default()
        }),
        None => {}
    }
}

/// Takes the column `column` out of every view mode.
pub fn remove_view_column(modes: &mut [ViewModeConfig], column: &str) {
    for mode in modes {
        mode.columns.retain(|candidate| candidate.id != column);
    }
}

/// The compiled custom columns of a configuration.
#[derive(Clone, Debug, Default)]
pub struct CustomColumns {
    columns: Vec<Arc<CustomColumn>>,
    /// The columns of e-mail messages.
    builtin: Vec<Arc<CustomColumn>>,
    problems: Vec<CustomColumnProblem>,
}

/// A ready-made template the column editor offers (from the cookbook of
/// docs/SCRIPTING.md).
#[derive(Clone, Copy, Debug)]
pub struct CustomColumnSample {
    /// Translatable; also the title of a column that has none yet.
    pub title: &'static str,
    pub template: &'static str,
    pub align: ColumnAlign,
}

macro_rules! sample {
    ($title:expr, $template:literal, $align:ident) => {
        CustomColumnSample {
            title: $title,
            template: $template,
            align: ColumnAlign::$align,
        }
    };
}

/// The ready-made templates of the column editor.
pub const CUSTOM_COLUMN_SAMPLES: &[CustomColumnSample] = &[
    sample!(n_!("Size in KiB"), "{size / 1024}", End),
    sample!(n_!("Exact size in bytes"), "{size} bytes", End),
    sample!(
        n_!("Date and time"),
        "{format(modified, \"%d.%m.%Y %H:%M\")}",
        Start
    ),
    sample!(n_!("Year"), "{format(modified, \"%Y\")}", Start),
    sample!(n_!("Name without extension"), "{stem(name)}", Start),
    sample!(n_!("Extension in capitals"), "{ext.to_upper()}", Start),
    sample!(
        n_!("Permissions"),
        "{mode_string(entry[\"unix.mode\"])}",
        Start
    ),
];

/// The template of a column that shows the field `key` of a plugin.
pub fn plugin_field_template(key: &str) -> String {
    format!("{{entry[\"{key}\"]}}")
}

fn single_field(template: &str) -> Option<String> {
    let key = template
        .trim()
        .strip_prefix("{entry[\"")?
        .strip_suffix("\"]}")?;
    (plugin_fields::is_field_key(key) && !key.contains('"')).then(|| key.to_owned())
}

/// Whether `id` can name a custom column.
pub fn valid_custom_column_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl CustomColumns {
    /// Compiles `configs`. A definition with an invalid or repeated id is ignored
    /// (see [`Self::problems`]); one whose template does not compile is kept, with
    /// [`CustomColumn::error`] set.
    pub fn build(engine: &ScriptEngine, configs: &[CustomColumnConfig]) -> Self {
        let mut columns = Vec::new();
        let mut problems = Vec::new();
        let mut seen = HashSet::new();
        for (index, config) in configs.iter().enumerate() {
            let mut problem = |reason: &str| {
                problems.push(CustomColumnProblem {
                    index,
                    id: config.id.clone(),
                    reason: reason.to_owned(),
                });
            };
            if !valid_custom_column_id(&config.id) {
                problem("the id must be 1 to 64 letters, digits, '-', '_' or '.'");
                continue;
            }
            if !seen.insert(config.id.as_str()) {
                problem("the id is already used by an earlier column");
                continue;
            }
            columns.push(Arc::new(CustomColumn {
                id: config.id.clone(),
                title: if config.title.trim().is_empty() {
                    config.id.clone()
                } else {
                    config.title.clone()
                },
                align: config.align,
                template: Template::compile(engine, &config.template)
                    .map_err(|error| error.to_string()),
                plugin_keys: plugin_fields::keys_in(&config.template),
                field: single_field(&config.template),
                builtin: false,
                runaways: AtomicU32::new(0),
                reported: AtomicBool::new(false),
            }));
        }
        let builtin = MESSAGE_COLUMNS
            .iter()
            .zip([messages::SENDER, messages::SUBJECT, messages::DATE])
            .filter_map(|(view_id, key)| {
                let template = plugin_field_template(key);
                Some(Arc::new(CustomColumn {
                    id: custom_column_id(view_id)?.to_owned(),
                    title: messages::label(key)?.0,
                    align: ColumnAlign::Start,
                    template: Template::compile(engine, &template)
                        .map_err(|error| error.to_string()),
                    plugin_keys: vec![key.to_owned()],
                    field: Some(key.to_owned()),
                    builtin: true,
                    runaways: AtomicU32::new(0),
                    reported: AtomicBool::new(false),
                }))
            })
            .collect();
        Self {
            columns,
            builtin,
            problems,
        }
    }

    /// The column `id`, of the configuration or built in.
    pub fn get(&self, id: &str) -> Option<&Arc<CustomColumn>> {
        self.columns
            .iter()
            .chain(&self.builtin)
            .find(|column| column.id == id)
    }

    /// The column of a view mode column id (`custom:<id>`).
    pub fn get_view(&self, view_id: &str) -> Option<&Arc<CustomColumn>> {
        self.get(custom_column_id(view_id)?)
    }

    /// The columns of the configuration.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<CustomColumn>> {
        self.columns.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// The ignored definitions.
    pub fn problems(&self) -> &[CustomColumnProblem] {
        &self.problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attrs, EntryKind, Location};
    use std::ffi::OsString;

    fn config(id: &str, template: &str) -> CustomColumnConfig {
        CustomColumnConfig {
            id: id.to_owned(),
            title: String::new(),
            template: template.to_owned(),
            ..CustomColumnConfig::default()
        }
    }

    fn file(name: &str, size: u64) -> Arc<Entry> {
        Arc::new(Entry {
            name: OsString::from(name),
            location: Location::local(format!("/t/{name}")),
            kind: EntryKind::File,
            size: Some(size),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }

    #[test]
    fn invalid_and_repeated_ids_are_ignored_with_a_reason() {
        let columns = CustomColumns::build(
            &ScriptEngine::new(),
            &[
                config("ok", "{name}"),
                config("", "{name}"),
                config("bad id", "{name}"),
                config("ok", "{size}"),
            ],
        );
        assert_eq!(columns.iter().count(), 1);
        let indexes: Vec<_> = columns.problems().iter().map(|p| p.index).collect();
        assert_eq!(indexes, [1, 2, 3]);
        assert!(columns.problems()[2].reason.contains("already used"));
        assert_eq!(columns.get("ok").unwrap().title, "ok");
        assert_eq!(columns.get_view("custom:ok").unwrap().id, "ok");
        assert!(columns.get_view("ok").is_none());
    }

    #[test]
    fn broken_template_keeps_the_column_with_an_error_and_empty_cells() {
        let columns = CustomColumns::build(&ScriptEngine::new(), &[config("bad", "{name +}")]);
        let column = columns.get("bad").unwrap();
        assert!(column.error().is_some());
        assert_eq!(column.render(&file("a", 1)), "");
        assert!(column.sort_value(&file("a", 1)).is_empty());
    }

    #[test]
    fn samples_compile_and_are_in_the_cookbook() {
        let engine = ScriptEngine::new();
        let docs = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/SCRIPTING.md"
        ))
        .unwrap_or_default();
        for sample in CUSTOM_COLUMN_SAMPLES {
            assert!(
                Template::compile(&engine, sample.template).is_ok(),
                "{}",
                sample.template
            );
            assert!(
                docs.is_empty() || docs.contains(sample.template),
                "{}",
                sample.template
            );
        }
    }

    #[test]
    fn ids_are_made_from_titles() {
        let free = |_: &str| false;
        assert_eq!(
            suggest_custom_column_id("Owner: group!", free),
            "owner-group"
        );
        assert_eq!(suggest_custom_column_id("  ", free), "column");
        assert_eq!(suggest_custom_column_id("Größe", free), "gr-e");
        assert_eq!(
            suggest_custom_column_id("KiB", |id| id == "kib" || id == "kib-2"),
            "kib-3"
        );
        let long = suggest_custom_column_id(&"a".repeat(100), free);
        assert!(valid_custom_column_id(&long));
    }

    #[test]
    fn view_modes_gain_hide_and_lose_a_column() {
        let mut mode = ViewModeConfig::default();
        let before = mode.columns.len();
        set_view_column(&mut mode, "custom:a", false);
        assert_eq!(mode.columns.len(), before);
        set_view_column(&mut mode, "custom:a", true);
        assert!(view_shows_column(&mode, "custom:a"));
        assert_eq!(mode.columns.len(), before + 1);
        set_view_column(&mut mode, "custom:a", false);
        assert!(!view_shows_column(&mode, "custom:a"));
        assert_eq!(mode.columns.len(), before + 1);
        let mut modes = [mode];
        remove_view_column(&mut modes, "custom:a");
        assert_eq!(modes[0].columns.len(), before);
    }

    #[test]
    fn failing_rows_render_empty() {
        let columns =
            CustomColumns::build(&ScriptEngine::new(), &[config("c", "{1 / (size - 1)}")]);
        let column = columns.get("c").unwrap();
        assert!(column.error().is_none());
        assert_eq!(column.render(&file("a", 1)), "");
        assert_eq!(column.render(&file("b", 3)), "0");
    }

    #[test]
    fn an_endless_template_is_given_up_after_a_few_files() {
        let columns = CustomColumns::build(&ScriptEngine::new(), &[config("c", "{ loop { } }")]);
        let column = columns.get("c").unwrap();
        assert!(!column.gave_up() && !column.take_report());
        for index in 0..100_000 {
            assert_eq!(column.render(&file("a", index)), "");
        }
        assert!(column.sort_value(&file("a", 1)).is_empty());
        assert!(column.gave_up());
        assert!(column.take_report());
        assert!(!column.take_report(), "told once");
    }

    #[test]
    fn a_template_that_only_fails_is_not_given_up() {
        let columns = CustomColumns::build(&ScriptEngine::new(), &[config("c", "{1 / size}")]);
        let column = columns.get("c").unwrap();
        for _ in 0..100 {
            assert_eq!(column.render(&file("a", 0)), "");
        }
        assert_eq!(column.render(&file("a", 1)), "1");
        assert!(!column.gave_up());
    }
}
