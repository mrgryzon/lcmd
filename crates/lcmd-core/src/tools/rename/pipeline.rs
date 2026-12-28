//! The rename pipeline: steps (masks, search and replace, case) followed by an
//! optional user script.
//!
//! Every step maps the names the previous step produced to new names ("next step" in
//! Total Commander); the first step starts from the file names. Each step has its own
//! masks, counter, search and replace and case. After the last step the optional Rhai
//! script post-processes each name. Compile once with [`RenamePipeline::compile`],
//! then build plans for any number of item lists.

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use rhai::{Dynamic, ImmutableString};
use thiserror::Error;

use super::mask::{Mask, MaskContext, MaskError, MediaUse, RenderError, media_variable};
use super::media::{MediaCache, MediaOutcome};
use super::search::{CompiledSearch, SearchError};
use super::{ExtensionMode, RenameCase, RenameSpec, split_name};
use crate::i18n::{Fill, gettext};
use crate::script::{Expression, ScriptEngine, ScriptError, SourcePosition, TimeFormatter};
use crate::{Entry, Location};

/// Variables of a rename script on top of the entry API (`name` shadows the entry's
/// `name`): the original file name, the new name so far, the 0-based position of the
/// item and the number of items.
pub(crate) const SCRIPT_VARIABLES: &[&str] = &["original", "name", "index", "count", "media"];

/// Why an item gets no new name.
pub(super) enum NameError {
    /// An error of the item: the plan cannot be executed.
    Failed(String),
    /// The file lacks a value: it keeps its name, the others are renamed.
    Skipped(String),
}

impl From<RenderError> for NameError {
    fn from(error: RenderError) -> Self {
        match error {
            RenderError::Missing(reason) => Self::Skipped(reason),
            other => Self::Failed(other.to_string()),
        }
    }
}

/// A rename: one or more steps and an optional post-processing script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenamePipeline {
    /// Applied in order; the result names of a step are the input of the next. An
    /// empty list leaves the names unchanged.
    pub steps: Vec<RenameSpec>,
    /// Rhai source of the script run after the last step; `None`, empty or blank
    /// means no script. See `docs/SCRIPTING.md`.
    pub script: Option<String>,
}

impl Default for RenamePipeline {
    /// One default step: names stay as they are.
    fn default() -> Self {
        Self::single(RenameSpec::default())
    }
}

impl From<RenameSpec> for RenamePipeline {
    fn from(spec: RenameSpec) -> Self {
        Self::single(spec)
    }
}

/// Which mask of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskPart {
    Name,
    Extension,
}

/// A pipeline that does not compile.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum PipelineError {
    /// A mask of step `step` (1-based) is invalid.
    #[error("{}", self.text())]
    Mask {
        step: usize,
        part: MaskPart,
        #[source]
        source: MaskError,
    },
    #[error("{}", self.text())]
    Search {
        step: usize,
        #[source]
        source: SearchError,
    },
    #[error("{}", self.text())]
    Script(#[source] ScriptError),
}

impl PipelineError {
    /// The user-facing message (translated through [`crate::i18n`]).
    fn text(&self) -> String {
        match self {
            // Translators: {step} is a step number (1, 2, ...), {error} the reason.
            Self::Mask {
                step,
                part: MaskPart::Name,
                source,
            } => gettext("step {step}, name mask: {error}")
                .fill(&[("step", step), ("error", source)]),
            // Translators: {step} is a step number (1, 2, ...), {error} the reason.
            Self::Mask {
                step,
                part: MaskPart::Extension,
                source,
            } => gettext("step {step}, extension mask: {error}")
                .fill(&[("step", step), ("error", source)]),
            // Translators: {step} is a step number (1, 2, ...), {error} the reason.
            Self::Search { step, source } => {
                gettext("step {step}: {error}").fill(&[("step", step), ("error", source)])
            }
            // Translators: {error} is the reason the rename script is invalid.
            Self::Script(source) => gettext("script: {error}").fill(&[("error", source)]),
        }
    }
}

impl RenamePipeline {
    pub fn single(spec: RenameSpec) -> Self {
        Self {
            steps: vec![spec],
            script: None,
        }
    }

    /// Compiles the masks, search rules and the script.
    pub fn compile(&self, engine: &ScriptEngine) -> Result<CompiledPipeline, PipelineError> {
        let mut steps = Vec::with_capacity(self.steps.len());
        for (index, spec) in self.steps.iter().enumerate() {
            let step = index + 1;
            let name_mask =
                Mask::compile(engine, &spec.mask).map_err(|source| PipelineError::Mask {
                    step,
                    part: MaskPart::Name,
                    source,
                })?;
            let extension_mask = spec
                .extension_mask
                .as_deref()
                .map(|mask| Mask::compile(engine, mask))
                .transpose()
                .map_err(|source| PipelineError::Mask {
                    step,
                    part: MaskPart::Extension,
                    source,
                })?;
            let search = spec
                .search_replace
                .as_ref()
                .map(|rule| rule.compile(spec.substitute, spec.first_only))
                .transpose()
                .map_err(|source| PipelineError::Search { step, source })?;
            steps.push(CompiledStep {
                spec: spec.clone(),
                name_mask,
                extension_mask,
                search,
            });
        }
        let script_media = self
            .script
            .as_deref()
            .map(MediaUse::scan)
            .unwrap_or_default();
        let script = match self
            .script
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            Some(source) => Some(
                Expression::compile_with(
                    engine,
                    source,
                    SourcePosition::new(1, 1),
                    SCRIPT_VARIABLES,
                )
                .map_err(PipelineError::Script)?,
            ),
            None => None,
        };
        Ok(CompiledPipeline {
            steps,
            script,
            script_media,
            formatter: Arc::clone(engine.time_formatter()),
        })
    }
}

struct CompiledStep {
    spec: RenameSpec,
    name_mask: Mask,
    extension_mask: Option<Mask>,
    search: Option<CompiledSearch>,
}

/// What a step needs to know about the item.
struct ItemContext<'a> {
    entry: &'a Entry,
    parent: &'a str,
    grandparent: &'a str,
    time: Option<SystemTime>,
    index: usize,
    count: usize,
    original: &'a str,
    media: Option<&'a MediaOutcome>,
}

/// A compiled [`RenamePipeline`].
pub struct CompiledPipeline {
    steps: Vec<CompiledStep>,
    script: Option<Expression>,
    script_media: MediaUse,
    formatter: Arc<dyn TimeFormatter>,
}

impl CompiledStep {
    fn uses(&self, test: impl Fn(&Mask) -> bool) -> bool {
        test(&self.name_mask) || self.extension_mask.as_ref().is_some_and(test)
    }

    fn apply(
        &self,
        item: &ItemContext<'_>,
        formatter: &dyn TimeFormatter,
        current: &str,
    ) -> Result<String, RenderError> {
        let (stem, extension) = split_name(current);
        let context = MaskContext {
            name: stem,
            extension,
            full: current,
            parent: item.parent,
            grandparent: item.grandparent,
            time: item.time,
            index: item.index,
            counter: &self.spec.counter,
            entry: item.entry,
            original: item.original,
            formatter,
            media: item.media,
        };
        let mut name = self.name_mask.render(&context)?;
        let mut new_extension = if let Some(mask) = &self.extension_mask {
            mask.render(&context)?
        } else if self.spec.extension_mode == ExtensionMode::Preserve
            && !self.name_mask.uses_extension()
        {
            extension.to_owned()
        } else {
            String::new()
        };
        if let Some(search) = &self.search {
            if self.spec.search_extension {
                let whole = join_name(&name, &new_extension);
                let replaced = search.apply(&whole);
                let (stem, extension) = split_name(&replaced);
                stem.clone_into(&mut name);
                extension.clone_into(&mut new_extension);
            } else {
                name = search.apply(&name);
            }
        }
        name = match self.spec.case {
            RenameCase::Keep => name,
            RenameCase::Lower => name.to_lowercase(),
            RenameCase::Upper => name.to_uppercase(),
            RenameCase::Title => title_case(&name),
        };
        Ok(join_name(&name, &new_extension))
    }
}

fn join_name(name: &str, extension: &str) -> String {
    if extension.is_empty() {
        name.to_owned()
    } else {
        format!("{name}.{extension}")
    }
}

fn title_case(value: &str) -> String {
    let mut uppercase = true;
    value
        .chars()
        .flat_map(|ch| {
            let converted = if ch.is_alphanumeric() {
                let converted = if uppercase {
                    ch.to_uppercase().collect::<String>()
                } else {
                    ch.to_lowercase().collect::<String>()
                };
                uppercase = false;
                converted
            } else {
                uppercase = true;
                ch.to_string()
            };
            converted.chars().collect::<Vec<_>>()
        })
        .collect()
}

impl CompiledPipeline {
    /// The new name of one item: through every step and the script. `Err` carries the
    /// message to show for the item.
    fn new_name(&self, item: &ItemContext<'_>, file_name: &str) -> Result<String, NameError> {
        let mut current = file_name.to_owned();
        for step in &self.steps {
            current = step.apply(item, &*self.formatter, &current)?;
        }
        if let Some(script) = &self.script {
            let media = match item.media {
                _ if !self.script_media.used => None,
                Some(outcome) => Some(outcome),
                None => return Err(RenderError::NotRead.into()),
            };
            let variables = [
                Dynamic::from(ImmutableString::from(item.original)),
                Dynamic::from(ImmutableString::from(current.as_str())),
                Dynamic::from_int(i64::try_from(item.index).unwrap_or(i64::MAX)),
                Dynamic::from_int(i64::try_from(item.count).unwrap_or(i64::MAX)),
                media_variable(media),
            ];
            let result = script
                .eval_with(item.entry, &variables)
                .map(|value| (!value.is_unit()).then(|| script.display(&value)));
            let nothing = result
                .as_ref()
                .map_or(true, |text| text.as_ref().is_none_or(String::is_empty));
            if nothing
                && let Some(media) = media
                && let Some(reason) = self
                    .script_media
                    .skip_reason(media, matches!(result, Ok(None)))
            {
                return Err(NameError::Skipped(reason));
            }
            if let Some(name) = result.map_err(|error| NameError::Failed(error.to_string()))? {
                current = name;
            }
        }
        Ok(current)
    }

    fn uses_parent(&self) -> bool {
        self.steps.iter().any(|step| step.uses(Mask::uses_parent))
    }

    fn uses_grandparent(&self) -> bool {
        self.steps
            .iter()
            .any(|step| step.uses(Mask::uses_grandparent))
    }

    /// True when a mask of a step or the script uses photo, music or video
    /// details: then they have to be read before the plan is built.
    pub fn uses_media(&self) -> bool {
        self.script_media.used || self.steps.iter().any(|step| step.uses(Mask::uses_media))
    }

    /// The new names of `entries`, in order (the counter follows it), before path,
    /// policy and conflict checks.
    pub(super) fn new_names(
        &self,
        entries: &[Entry],
        media: Option<&MediaCache>,
    ) -> Vec<Result<String, NameError>> {
        let mut names = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            let Location::Local(from) = &entry.location else {
                names.push(Err(NameError::Failed(gettext(
                    "only local files can be renamed",
                ))));
                continue;
            };
            let parent = from.parent().unwrap_or_else(|| Path::new(""));
            let Some(file_name) = from.file_name().unwrap_or_default().to_str() else {
                names.push(Err(NameError::Failed(gettext(
                    "filename is not valid UTF-8",
                ))));
                continue;
            };
            let parent_name = parent.file_name().unwrap_or_default().to_str();
            if parent_name.is_none() && self.uses_parent() {
                names.push(Err(NameError::Failed(gettext(
                    "parent folder name is not valid UTF-8",
                ))));
                continue;
            }
            let grandparent_name = parent
                .parent()
                .and_then(Path::file_name)
                .unwrap_or_default()
                .to_str();
            if grandparent_name.is_none() && self.uses_grandparent() {
                names.push(Err(NameError::Failed(gettext(
                    "grandparent folder name is not valid UTF-8",
                ))));
                continue;
            }
            let context = ItemContext {
                entry,
                parent: parent_name.unwrap_or_default(),
                grandparent: grandparent_name.unwrap_or_default(),
                time: entry.modified.or(entry.created),
                index,
                count: entries.len(),
                original: file_name,
                media: media.and_then(|media| media.get(entry)),
            };
            names.push(self.new_name(&context, file_name));
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    use super::*;
    use crate::rename::{RenameCounter, RenamePlan, SearchReplace};
    use crate::{Attrs, EntryKind};

    fn entry(path: &str) -> Entry {
        let path = PathBuf::from(path);
        Entry {
            name: path.file_name().unwrap_or_default().to_os_string(),
            location: Location::local(&path),
            kind: EntryKind::File,
            size: Some(10),
            modified: Some(UNIX_EPOCH),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        }
    }

    fn step(mask: &str) -> RenameSpec {
        RenameSpec {
            mask: mask.into(),
            ..RenameSpec::default()
        }
    }

    fn names(pipeline: &RenamePipeline, files: &[&str]) -> Vec<String> {
        let entries = files
            .iter()
            .map(|file| entry(&format!("/nonexistent-lcmd/dir/{file}")))
            .collect::<Vec<_>>();
        let plan = RenamePlan::build_pipeline(&entries, pipeline, &ScriptEngine::new());
        plan.items
            .iter()
            .map(|item| {
                item.error
                    .clone()
                    .unwrap_or_else(|| item.to.file_name().unwrap().to_string_lossy().into_owned())
            })
            .collect()
    }

    fn pipeline(steps: Vec<RenameSpec>, script: Option<&str>) -> RenamePipeline {
        RenamePipeline {
            steps,
            script: script.map(str::to_owned),
        }
    }

    #[test]
    fn masks_extension_masks_and_the_preserved_extension() {
        let one = |spec: RenameSpec| names(&pipeline(vec![spec], None), &["a.txt", "b"]);
        assert_eq!(one(step("x[N]")), ["xa.txt", "xb"]);
        assert_eq!(one(step("[N]-[C]")), ["a-001.txt", "b-002"]);
        assert_eq!(
            one(RenameSpec {
                extension_mask: Some("[E][C:1]".into()),
                ..step("[N]")
            }),
            ["a.txt1", "b.2"]
        );
        assert_eq!(
            one(RenameSpec {
                extension_mask: Some(String::new()),
                ..step("[N]")
            }),
            ["a", "b"]
        );
        assert_eq!(
            one(RenameSpec {
                extension_mode: ExtensionMode::Rename,
                ..step("new[C]")
            }),
            ["new001", "new002"]
        );
    }

    #[test]
    fn counter_follows_the_item_order() {
        let spec = RenameSpec {
            counter: RenameCounter {
                start: 5,
                step: -2,
                digits: 2,
            },
            ..step("[C]")
        };
        assert_eq!(
            names(&pipeline(vec![spec], None), &["x.a", "y.a", "z.a"]),
            ["05.a", "03.a", "01.a"]
        );
    }

    #[test]
    fn search_and_replace_runs_after_the_mask_and_before_case() {
        let spec = RenameSpec {
            search_replace: Some(SearchReplace {
                search: "ä|ö".into(),
                replace: "ae|oe".into(),
                regex: false,
                case_sensitive: false,
            }),
            case: RenameCase::Upper,
            ..step("[N]_x")
        };
        assert_eq!(
            names(&pipeline(vec![spec], None), &["bär.txt"]),
            ["BAER_X.txt"]
        );
    }

    #[test]
    fn search_can_include_the_extension() {
        let rule = SearchReplace {
            search: ".txt".into(),
            replace: ".md".into(),
            regex: false,
            case_sensitive: true,
        };
        let without = RenameSpec {
            search_replace: Some(rule.clone()),
            ..step("[N]")
        };
        let with = RenameSpec {
            search_replace: Some(rule),
            search_extension: true,
            ..step("[N]")
        };
        assert_eq!(names(&pipeline(vec![without], None), &["a.txt"]), ["a.txt"]);
        assert_eq!(names(&pipeline(vec![with], None), &["a.txt"]), ["a.md"]);
    }

    #[test]
    fn subst_replaces_the_whole_name_but_not_the_extension() {
        let spec = RenameSpec {
            search_replace: Some(SearchReplace {
                search: r"^(\d+)_.*$".into(),
                replace: "no$1".into(),
                regex: true,
                case_sensitive: true,
            }),
            substitute: true,
            ..step("[N]")
        };
        assert_eq!(
            names(&pipeline(vec![spec], None), &["12_foo.txt", "bar.txt"]),
            ["no12.txt", "bar.txt"]
        );
    }

    #[test]
    fn steps_feed_each_other() {
        let first = step("[N]_[C]");
        let second = RenameSpec {
            case: RenameCase::Upper,
            counter: RenameCounter {
                start: 10,
                step: 10,
                digits: 2,
            },
            ..step("[N]-[C]")
        };
        let third = RenameSpec {
            extension_mask: Some("[E]x".into()),
            ..step("[N1-3]")
        };
        assert_eq!(
            names(&pipeline(vec![first, second, third], None), &["a.b", "c.d"]),
            ["A_0.bx", "C_0.dx"]
        );
        // The second step sees the first step's extension.
        let rename = RenameSpec {
            extension_mask: Some("md".into()),
            ..step("[N]")
        };
        let again = step("[N].[E]x");
        assert_eq!(
            names(&pipeline(vec![rename, again], None), &["a.txt"]),
            ["a.mdx"]
        );
        assert_eq!(names(&pipeline(vec![], None), &["a.txt"]), ["a.txt"]);
    }

    #[test]
    fn parent_and_grandparent_masks() {
        assert_eq!(
            names(&pipeline(vec![step("[G]_[P]_[N]")], None), &["a.txt"]),
            ["nonexistent-lcmd_dir_a.txt"]
        );
    }

    #[test]
    fn script_post_processes_names() {
        let run = |script: &str| {
            names(
                &pipeline(vec![step("[N]x")], Some(script)),
                &["a.txt", "b.txt"],
            )
        };
        assert_eq!(run(""), ["ax.txt", "bx.txt"]);
        assert_eq!(run("  \n"), ["ax.txt", "bx.txt"]);
        assert_eq!(run("name"), ["ax.txt", "bx.txt"]);
        assert_eq!(run("name.to_upper()"), ["AX.TXT", "BX.TXT"]);
        assert_eq!(run("()"), ["ax.txt", "bx.txt"]);
        assert_eq!(run("if index == 0 { \"first\" }"), ["first", "bx.txt"]);
        assert_eq!(run("original + \"-\" + count"), ["a.txt-2", "b.txt-2"]);
        assert_eq!(
            run("`${stem(name)}_${index}.${ext}`"),
            ["ax_0.txt", "bx_1.txt"]
        );
        assert_eq!(run("entry[\"size\"] + index"), ["10", "11"]);
        assert_eq!(
            run("fn tag(s) { s + \"!\" }\ntag(name)"),
            ["ax.txt!", "bx.txt!"]
        );
    }

    #[test]
    fn documented_examples_work() {
        let script = "let base = stem(name);\nlet suffix = if ext == () { \"\" } else { \".\" + ext.to_upper() };\nbase + \"_\" + pad_left(index + 1, count.to_string().len(), '0') + suffix";
        assert_eq!(
            names(&pipeline(vec![step("[N]")], Some(script)), &["a.txt", "b"]),
            ["a_1.TXT", "b_2"]
        );
        assert_eq!(
            names(
                &pipeline(vec![step("[=[\"a\", \"b\"][index % 2]]-[N]")], None),
                &["x.t", "y.t", "z.t"]
            ),
            ["a-x.t", "b-y.t", "a-z.t"]
        );
        assert_eq!(
            names(
                &pipeline(vec![step("[=format(modified, \"%Y-%m-%d\")] [N]")], None),
                &["r.t"]
            ),
            ["1970-01-01 r.t"]
        );
    }

    #[test]
    fn script_errors_are_per_item() {
        let result = names(
            &pipeline(
                vec![step("[N]")],
                Some("if index == 1 { 1 / 0 } else { name }"),
            ),
            &["a", "b", "c"],
        );
        assert_eq!(result[0], "a");
        assert!(result[1].contains("script error"), "{}", result[1]);
        assert_eq!(result[2], "c");
        let plan = RenamePlan::build_pipeline(
            &[entry("/nonexistent-lcmd/a"), entry("/nonexistent-lcmd/b")],
            &pipeline(
                vec![step("[N]")],
                Some("if index == 1 { 1 / 0 } else { name }"),
            ),
            &ScriptEngine::new(),
        );
        assert!(!plan.is_valid());
        assert!(plan.execute().is_err());
    }

    #[test]
    fn script_limits_apply_and_compile_errors_fail_the_plan() {
        let looped = names(&pipeline(vec![step("[N]")], Some("loop { }")), &["a"]);
        assert!(looped[0].contains("too many operations"), "{}", looped[0]);
        let broken = names(&pipeline(vec![step("[N]")], Some("let = ;")), &["a", "b"]);
        assert!(
            broken.iter().all(|error| error.starts_with("script:")),
            "{broken:?}"
        );
        let engine = ScriptEngine::new();
        let error = pipeline(vec![step("ok"), step("x[")], None)
            .compile(&engine)
            .err()
            .expect("error");
        assert!(matches!(
            error,
            PipelineError::Mask {
                step: 2,
                part: MaskPart::Name,
                source: MaskError::Unterminated { column: 2 }
            }
        ));
        assert!(error.to_string().starts_with("step 2, name mask"));
    }

    #[test]
    fn invalid_masks_and_regexes_mark_every_item() {
        let bad_mask = names(&pipeline(vec![step("[N")], None), &["a", "b"]);
        assert!(bad_mask.iter().all(|text| text.contains("unterminated")));
        let bad_regex = names(
            &pipeline(
                vec![RenameSpec {
                    search_replace: Some(SearchReplace {
                        search: "(".into(),
                        regex: true,
                        ..SearchReplace::default()
                    }),
                    ..step("[N]")
                }],
                None,
            ),
            &["a"],
        );
        assert!(bad_regex[0].contains("regular expression"));
    }

    #[test]
    fn expression_errors_make_the_item_an_error() {
        let result = names(
            &pipeline(vec![step("[=if index == 1 { 1 / 0 } else { 5 }]")], None),
            &["a", "b"],
        );
        assert_eq!(result[0], "5");
        assert!(result[1].contains("script error"), "{}", result[1]);
    }
}
