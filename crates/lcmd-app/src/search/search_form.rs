//! The search window's options as plain data: validation, the conversion to a
//! [`SearchQuery`], the remembered last options with recent name patterns, and
//! the table of search-result listings that panels show a chip for.
//!
//! Nothing here touches a widget, so the matching rules are unit tested.

use std::cell::RefCell;
use std::collections::HashMap;

use lcmd_core::{
    ContentQuery, Location, Pattern, PatternKind, SearchAttrs, SearchEncoding, SearchKind,
    SearchQuery, SearchRange,
};
use serde::{Deserialize, Serialize};

use crate::i18n::{Fill, gettext};

/// How many recent name patterns the search window remembers.
pub(crate) const RECENT_LIMIT: usize = 12;

/// How the "Contains" text is interpreted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ContentMode {
    #[default]
    Text,
    Regex,
    Hex,
}

impl ContentMode {
    pub(crate) fn index(self) -> u32 {
        self as u32
    }

    pub(crate) fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Regex,
            2 => Self::Hex,
            _ => Self::Text,
        }
    }
}

/// A problem with one field of the form; `field` is the widget id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Problem {
    pub field: &'static str,
    pub message: String,
}

fn problem(field: &'static str, message: impl Into<String>) -> Problem {
    Problem {
        field,
        message: message.into(),
    }
}

/// Every option of the search window, as typed.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Form {
    pub root: String,
    pub extra_roots: String,
    /// Name glob (`;` separates several, `|x` excludes) or regular expression.
    pub name: String,
    pub name_regex: bool,
    /// Applies to the name, the excluded names and the contents.
    pub match_case: bool,
    pub content: String,
    pub content_mode: ContentMode,
    pub whole_word: bool,
    /// 0 automatic, 1 UTF-8, 2 UTF-16 LE, 3 UTF-16 BE.
    pub encoding: u32,
    pub exclude: String,
    /// Only entries whose comment contains this text (ignoring case).
    pub comment: String,
    pub min_size: String,
    pub max_size: String,
    pub min_date: String,
    pub max_date: String,
    pub depth: String,
    /// 0 files and directories, 1 files only, 2 directories only.
    pub kind: u32,
    /// 0 any, 1 yes, 2 no.
    pub hidden: u32,
    pub readonly: u32,
    pub follow: bool,
    pub archives: bool,
    pub one_file_system: bool,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            root: String::new(),
            extra_roots: String::new(),
            name: String::new(),
            name_regex: false,
            match_case: false,
            content: String::new(),
            content_mode: ContentMode::Text,
            whole_word: false,
            encoding: 0,
            exclude: String::new(),
            comment: String::new(),
            min_size: String::new(),
            max_size: String::new(),
            min_date: String::new(),
            max_date: String::new(),
            depth: String::new(),
            kind: 0,
            hidden: 0,
            readonly: 0,
            follow: false,
            archives: false,
            one_file_system: false,
        }
    }
}

fn optional_flag(choice: u32) -> Option<bool> {
    match choice {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

fn number<T: std::str::FromStr>(field: &'static str, text: &str) -> Result<Option<T>, Problem> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse().map(Some).map_err(|_| {
        problem(
            field,
            gettext("Enter a whole number, or leave the field empty"),
        )
    })
}

fn take<T>(problems: &mut Vec<Problem>, result: Result<T, Problem>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            problems.push(error);
            None
        }
    }
}

fn date(
    field: &'static str,
    text: &str,
    end: bool,
) -> Result<Option<std::time::SystemTime>, Problem> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    lcmd_core::mark_conditions::parse_date(text, end)
        .map(Some)
        .map_err(|_| problem(field, gettext("Use the date format YYYY-MM-DD")))
}

impl Form {
    /// The name pattern as the shared pattern engine sees it.
    pub(crate) fn name_pattern(&self) -> Pattern {
        Pattern {
            kind: if self.name_regex {
                PatternKind::Regex
            } else {
                PatternKind::Glob
            },
            text: self.name.trim().to_owned(),
            case_sensitive: self.match_case,
        }
    }

    pub(crate) fn content_query(&self) -> Option<ContentQuery> {
        if self.content.is_empty() {
            return None;
        }
        let encoding = match self.encoding {
            1 => SearchEncoding::Utf8,
            2 => SearchEncoding::Utf16Le,
            3 => SearchEncoding::Utf16Be,
            _ => SearchEncoding::Auto,
        };
        let content = self.content.clone();
        Some(match self.content_mode {
            ContentMode::Regex => ContentQuery::Regex {
                pattern: content,
                case_sensitive: self.match_case,
                whole_word: self.whole_word,
                encoding,
            },
            ContentMode::Hex => ContentQuery::Hex { pattern: content },
            ContentMode::Text => ContentQuery::Text {
                needle: content,
                case_sensitive: self.match_case,
                whole_word: self.whole_word,
                encoding,
            },
        })
    }

    /// The folders searched.
    pub fn roots(&self) -> Vec<Location> {
        std::iter::once(self.root.trim())
            .chain(self.extra_roots.split(';').map(str::trim))
            .filter(|root| !root.is_empty())
            .map(Location::local)
            .collect()
    }

    /// Builds the query, or lists every field that cannot be used. A search
    /// that cannot start never starts: an invalid regular expression is
    /// reported here instead of failing on the worker thread.
    pub(crate) fn to_query(&self) -> Result<SearchQuery, Vec<Problem>> {
        let mut problems = Vec::new();
        let root = self.root.trim();
        if root.is_empty() {
            problems.push(problem("root", gettext("Choose the folder to search in")));
        }
        let name_mask = take(
            &mut problems,
            self.name_pattern()
                .compile()
                .map_err(|error| problem("mask", error.to_string())),
        );
        let fold = if self.match_case { "" } else { "(?i)" };
        let exclude = take(
            &mut problems,
            self.exclude
                .split(';')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| {
                    lcmd_core::Mask::parse(&format!("{fold}{part}"))
                        .map_err(|error| problem("exclude", error.to_string()))
                })
                .collect::<Result<Vec<_>, _>>(),
        );
        let content = self.content_query();
        if let Some(content) = &content {
            take(
                &mut problems,
                lcmd_core::validate_content(content).map_err(|message| problem("content", message)),
            );
        }
        let min_size = take(&mut problems, number::<u64>("min_size", &self.min_size)).flatten();
        let max_size = take(&mut problems, number::<u64>("max_size", &self.max_size)).flatten();
        let min_date = take(&mut problems, date("min_date", &self.min_date, false)).flatten();
        let max_date = take(&mut problems, date("max_date", &self.max_date, true)).flatten();
        let max_depth = take(&mut problems, number::<usize>("depth", &self.depth)).flatten();
        if min_size.zip(max_size).is_some_and(|(min, max)| min > max) {
            problems.push(problem(
                "max_size",
                gettext("The maximum size is below the minimum"),
            ));
        }
        if min_date.zip(max_date).is_some_and(|(min, max)| min > max) {
            problems.push(problem(
                "max_date",
                gettext("The latest date is before the earliest"),
            ));
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        Ok(SearchQuery {
            roots: self.roots(),
            name_mask: name_mask.unwrap_or_default(),
            name_regex: None,
            exclude: exclude.unwrap_or_default(),
            content,
            size: SearchRange {
                min: min_size,
                max: max_size,
            },
            modified: SearchRange {
                min: min_date,
                max: max_date,
            },
            // Where comments are kept is set by the window that runs it.
            comment: lcmd_core::comments::CommentFilter::new(
                &self.comment,
                lcmd_core::CommentStorage::DescriptIon,
                lcmd_core::code_page::CodePage::Cp1252,
            ),
            attrs: SearchAttrs {
                hidden: optional_flag(self.hidden),
                readonly: optional_flag(self.readonly),
                kind: match self.kind {
                    1 => SearchKind::Files,
                    2 => SearchKind::Directories,
                    _ => SearchKind::Any,
                },
            },
            max_depth,
            follow_symlinks: self.follow,
            search_in_archives: self.archives,
            one_file_system: self.one_file_system,
            fs_probe: None,
            report_progress: true,
        })
    }
}

/// One option that differs from the default and is shown as a removable chip
/// under the search bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Filter {
    Kind,
    MatchCase,
    WholeWord,
    Encoding,
    Exclude,
    Comment,
    MinSize,
    MaxSize,
    MinDate,
    MaxDate,
    Hidden,
    Readonly,
    Depth,
    ExtraRoots,
    Follow,
    Archives,
    OneFileSystem,
}

/// A chip: the option and its label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chip {
    pub filter: Filter,
    pub label: String,
}

fn size_label(text: &str) -> String {
    text.trim().parse::<u64>().map_or_else(
        |_| text.trim().to_owned(),
        crate::appearance::size_format::format,
    )
}

impl Form {
    /// The options that are not at their default, in the order of the filter
    /// popover, with the labels of their chips.
    pub(crate) fn chips(&self) -> Vec<Chip> {
        let mut chips = Vec::new();
        let mut add = |filter, label: String| chips.push(Chip { filter, label });
        match self.kind {
            1 => add(Filter::Kind, gettext("Files only")),
            2 => add(Filter::Kind, gettext("Folders only")),
            _ => {}
        }
        if self.match_case {
            add(Filter::MatchCase, gettext("Match case"));
        }
        if self.whole_word {
            add(Filter::WholeWord, gettext("Whole words"));
        }
        if let Some(name) =
            ["UTF-8", "UTF-16 LE", "UTF-16 BE"].get(self.encoding.wrapping_sub(1) as usize)
        {
            // Translators: a chip under the search bar; {encoding} is "UTF-8" or similar.
            add(
                Filter::Encoding,
                gettext("Encoding {encoding}").fill(&[("encoding", name)]),
            );
        }
        if !self.exclude.trim().is_empty() {
            // Translators: a chip under the search bar; {names} are the excluded name patterns.
            add(
                Filter::Exclude,
                gettext("Not {names}").fill(&[("names", &self.exclude.trim())]),
            );
        }
        if !self.comment.trim().is_empty() {
            // Translators: a chip under the search bar; {text} is the text a comment must contain.
            add(
                Filter::Comment,
                gettext("Comment: {text}").fill(&[("text", &self.comment.trim())]),
            );
        }
        if !self.min_size.trim().is_empty() {
            // Translators: a chip under the search bar; {size} is a size such as "1.5 MB".
            add(
                Filter::MinSize,
                gettext("Size at least {size}").fill(&[("size", &size_label(&self.min_size))]),
            );
        }
        if !self.max_size.trim().is_empty() {
            // Translators: a chip under the search bar; {size} is a size such as "1.5 MB".
            add(
                Filter::MaxSize,
                gettext("Size at most {size}").fill(&[("size", &size_label(&self.max_size))]),
            );
        }
        if !self.min_date.trim().is_empty() {
            // Translators: a chip under the search bar; {date} is a date such as 2024-03-01.
            add(
                Filter::MinDate,
                gettext("Modified since {date}").fill(&[("date", &self.min_date.trim())]),
            );
        }
        if !self.max_date.trim().is_empty() {
            // Translators: a chip under the search bar; {date} is a date such as 2024-03-01.
            add(
                Filter::MaxDate,
                gettext("Modified until {date}").fill(&[("date", &self.max_date.trim())]),
            );
        }
        match self.hidden {
            1 => add(Filter::Hidden, gettext("Hidden only")),
            2 => add(Filter::Hidden, gettext("Not hidden")),
            _ => {}
        }
        match self.readonly {
            1 => add(Filter::Readonly, gettext("Read-only only")),
            2 => add(Filter::Readonly, gettext("Not read-only")),
            _ => {}
        }
        if !self.depth.trim().is_empty() {
            // Translators: a chip under the search bar; {depth} is a number of folder levels.
            add(
                Filter::Depth,
                gettext("Depth {depth}").fill(&[("depth", &self.depth.trim())]),
            );
        }
        if !self.extra_roots.trim().is_empty() {
            // Translators: a chip under the search bar; {folders} are more folders searched.
            add(
                Filter::ExtraRoots,
                gettext("Also in {folders}").fill(&[("folders", &self.extra_roots.trim())]),
            );
        }
        if self.follow {
            add(Filter::Follow, gettext("Following links"));
        }
        if self.archives {
            add(Filter::Archives, gettext("Inside archives"));
        }
        if self.one_file_system {
            add(Filter::OneFileSystem, gettext("This file system only"));
        }
        chips
    }

    /// Puts one option back to its default (removing its chip).
    pub(crate) fn clear_filter(&mut self, filter: Filter) {
        let default = Self::default();
        match filter {
            Filter::Kind => self.kind = default.kind,
            Filter::MatchCase => self.match_case = false,
            Filter::WholeWord => self.whole_word = false,
            Filter::Encoding => self.encoding = default.encoding,
            Filter::Exclude => self.exclude.clear(),
            Filter::Comment => self.comment.clear(),
            Filter::MinSize => self.min_size.clear(),
            Filter::MaxSize => self.max_size.clear(),
            Filter::MinDate => self.min_date.clear(),
            Filter::MaxDate => self.max_date.clear(),
            Filter::Hidden => self.hidden = default.hidden,
            Filter::Readonly => self.readonly = default.readonly,
            Filter::Depth => self.depth.clear(),
            Filter::ExtraRoots => self.extra_roots.clear(),
            Filter::Follow => self.follow = false,
            Filter::Archives => self.archives = false,
            Filter::OneFileSystem => self.one_file_system = false,
        }
    }
}

/// The remembered options and recent name patterns, kept in the session file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Prefs {
    pub last: Option<Form>,
    pub recent_names: Vec<Pattern>,
}

thread_local! {
    static PREFS: RefCell<Prefs> = RefCell::new(Prefs::default());
    static RESULTS: RefCell<HashMap<String, ResultsInfo>> = RefCell::new(HashMap::new());
}

/// Restores the remembered options from the session (`None` or damaged data
/// leaves the defaults).
pub(crate) fn load_prefs(value: Option<&toml::Value>) {
    let prefs = value
        .and_then(|value| value.clone().try_into::<Prefs>().ok())
        .unwrap_or_default();
    PREFS.with(|cell| *cell.borrow_mut() = prefs);
}

/// The options to store in the session.
pub(crate) fn dump_prefs() -> Option<toml::Value> {
    PREFS.with(|cell| toml::Value::try_from(cell.borrow().clone()).ok())
}

pub(crate) fn prefs() -> Prefs {
    PREFS.with(|cell| cell.borrow().clone())
}

/// Remembers `form` as the last used options and records its name pattern.
pub(crate) fn remember(form: &Form) {
    PREFS.with(|cell| {
        let mut prefs = cell.borrow_mut();
        prefs.last = Some(form.clone());
        lcmd_core::push_recent(&mut prefs.recent_names, form.name_pattern(), RECENT_LIMIT);
    });
}

pub(crate) fn clear_recent_names() {
    PREFS.with(|cell| cell.borrow_mut().recent_names.clear());
}

/// What a panel needs to show the "Search results" chip for a result listing.
#[derive(Clone, Debug)]
pub(crate) struct ResultsInfo {
    pub form: Form,
    /// Where the panel was before the results replaced its listing.
    pub origin: Location,
}

pub(crate) fn register_results(id: &str, info: ResultsInfo) {
    RESULTS.with(|cell| {
        cell.borrow_mut().insert(id.to_owned(), info);
    });
}

/// The virtual locations of all search results listed in panels so far.
pub(crate) fn results_locations() -> Vec<Location> {
    RESULTS.with(|cell| {
        cell.borrow()
            .keys()
            .map(|id| Location::Virtual { id: id.clone() })
            .collect()
    })
}

/// Forgets the search results `used` says no to and returns their locations.
pub(crate) fn forget_results(used: &dyn Fn(&Location) -> bool) -> Vec<Location> {
    let unused: Vec<Location> = results_locations()
        .into_iter()
        .filter(|location| !used(location))
        .collect();
    RESULTS.with_borrow_mut(|results| {
        results.retain(|id, _| used(&Location::Virtual { id: id.clone() }));
    });
    unused
}

pub(crate) fn results_info(location: &Location) -> Option<ResultsInfo> {
    match location {
        Location::Virtual { id } => RESULTS.with(|cell| cell.borrow().get(id).cloned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form {
            root: "/tmp".into(),
            ..Form::default()
        }
    }

    fn fields(result: Result<SearchQuery, Vec<Problem>>) -> Vec<&'static str> {
        result.unwrap_err().iter().map(|p| p.field).collect()
    }

    #[test]
    fn default_form_searches_everything_in_the_root() {
        let query = form().to_query().unwrap();
        assert_eq!(query.roots.len(), 1);
        assert!(query.name_mask.matches("anything.txt"));
        assert_eq!(query.attrs.kind, SearchKind::Any);
        assert!(query.content.is_none());
        assert_eq!(fields(Form::default().to_query()), ["root"]);
    }

    #[test]
    fn glob_names_are_case_insensitive_unless_match_case() {
        let mut form = form();
        form.name = "*.RS;*.toml".into();
        let query = form.to_query().unwrap();
        assert!(query.name_mask.matches("main.rs"));
        assert!(query.name_mask.matches("Cargo.TOML"));
        assert!(!query.name_mask.matches("main.py"));
        form.match_case = true;
        let query = form.to_query().unwrap();
        assert!(!query.name_mask.matches("main.rs"));
        assert!(query.name_mask.matches("main.RS"));
    }

    #[test]
    fn regex_names_match_anywhere_and_honour_case() {
        let mut form = form();
        form.name_regex = true;
        form.name = r"^lib\d+\.so$".into();
        let query = form.to_query().unwrap();
        assert!(query.name_mask.matches("lib12.so"));
        assert!(query.name_mask.matches("LIB1.SO"));
        assert!(!query.name_mask.matches("lib.so"));
        form.name = "test".into();
        assert!(form.to_query().unwrap().name_mask.matches("my_test_file"));
        form.match_case = true;
        assert!(!form.to_query().unwrap().name_mask.matches("my_TEST_file"));
        // A glob metacharacter is an ordinary regex when the mode says so.
        form.name = "*".into();
        assert_eq!(fields(form.to_query()), ["mask"]);
    }

    #[test]
    fn invalid_regular_expressions_are_reported_not_ignored() {
        let mut form = form();
        form.name_regex = true;
        form.name = "(unclosed".into();
        let errors = form.to_query().unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].field, "mask");
        assert_ne!(errors[0].message, "");
        form.name_regex = false;
        assert!(form.to_query().is_ok(), "the same text is a fine glob");

        form.content = "[a-".into();
        form.content_mode = ContentMode::Regex;
        assert_eq!(fields(form.to_query()), ["content"]);
        form.content_mode = ContentMode::Text;
        assert!(form.to_query().is_ok(), "plain text is never a regex");
        form.content_mode = ContentMode::Hex;
        assert_eq!(fields(form.to_query()), ["content"]);
        form.content = "CA FE 00".into();
        assert!(form.to_query().is_ok());
    }

    #[test]
    fn both_name_and_content_errors_are_listed_together() {
        let mut form = form();
        form.name_regex = true;
        form.name = "(".into();
        form.content_mode = ContentMode::Regex;
        form.content = "(".into();
        assert_eq!(fields(form.to_query()), ["mask", "content"]);
    }

    #[test]
    fn content_modes_map_to_queries() {
        let mut form = form();
        form.content = "needle".into();
        assert!(matches!(
            form.to_query().unwrap().content,
            Some(ContentQuery::Text {
                case_sensitive: false,
                ..
            })
        ));
        form.content_mode = ContentMode::Regex;
        form.match_case = true;
        assert!(matches!(
            form.to_query().unwrap().content,
            Some(ContentQuery::Regex {
                case_sensitive: true,
                ..
            })
        ));
    }

    #[test]
    fn type_filter_maps_to_kinds() {
        let mut form = form();
        for (index, kind) in [
            (0, SearchKind::Any),
            (1, SearchKind::Files),
            (2, SearchKind::Directories),
        ] {
            form.kind = index;
            assert_eq!(form.to_query().unwrap().attrs.kind, kind);
        }
    }

    #[test]
    fn numbers_dates_and_ranges_are_validated() {
        let mut form = form();
        form.min_size = "10".into();
        form.max_size = "5".into();
        assert_eq!(fields(form.to_query()), ["max_size"]);
        form.max_size = "x".into();
        assert_eq!(fields(form.to_query()), ["max_size"]);
        form.max_size = "100".into();
        form.depth = "-1".into();
        assert_eq!(fields(form.to_query()), ["depth"]);
        form.depth = "2".into();
        form.min_date = "2024-02-30".into();
        assert_eq!(fields(form.to_query()), ["min_date"]);
        form.min_date = "2024-03-01".into();
        form.max_date = "2024-01-01".into();
        assert_eq!(fields(form.to_query()), ["max_date"]);
        form.max_date = "2024-03-01".into();
        let query = form.to_query().unwrap();
        assert_eq!(query.max_depth, Some(2));
        assert_eq!(query.size.max, Some(100));
        assert!(query.modified.min < query.modified.max, "end is inclusive");
    }

    #[test]
    fn a_comment_text_makes_a_comment_criterion() {
        let mut form = Form {
            root: "/tmp".into(),
            ..Form::default()
        };
        assert!(form.to_query().unwrap().comment.is_none());
        form.comment = "  Report ".into();
        let query = form.to_query().unwrap();
        assert_eq!(query.comment.unwrap().needle(), "report");
    }

    #[test]
    fn extra_roots_and_excludes_are_split_on_semicolons() {
        let mut form = form();
        form.extra_roots = " /a ; ;/b".into();
        form.exclude = "*.o; *.TMP".into();
        let query = form.to_query().unwrap();
        assert_eq!(query.roots.len(), 3);
        assert_eq!(query.exclude.len(), 2);
        assert!(query.exclude[1].matches("x.tmp"));
    }

    #[test]
    fn prefs_round_trip_and_recents_are_deduplicated() {
        load_prefs(None);
        let mut form = form();
        form.name = "*.rs".into();
        form.name_regex = false;
        remember(&form);
        form.name = "^a".into();
        form.name_regex = true;
        remember(&form);
        form.name = "*.rs".into();
        form.name_regex = false;
        remember(&form);
        let prefs = prefs();
        assert_eq!(prefs.recent_names.len(), 2);
        assert_eq!(prefs.recent_names[0].text, "*.rs");
        assert_eq!(prefs.last.as_ref(), Some(&form));
        let value = dump_prefs().unwrap();
        load_prefs(None);
        assert_eq!(self::prefs().last, None);
        load_prefs(Some(&value));
        assert_eq!(self::prefs(), prefs);
        load_prefs(Some(&toml::Value::String("garbage".into())));
        assert_eq!(self::prefs(), Prefs::default());
        // An empty name is not a recent pattern.
        form.name.clear();
        remember(&form);
        assert_eq!(self::prefs().recent_names.len(), 0);
    }

    #[test]
    fn chips_list_the_options_that_are_not_default_and_can_be_cleared() {
        let mut form = form();
        assert_eq!(form.chips().len(), 0);
        form.kind = 1;
        form.match_case = true;
        form.exclude = "*.o".into();
        form.min_size = "2048".into();
        form.hidden = 2;
        form.encoding = 1;
        let chips = form.chips();
        let filters: Vec<_> = chips.iter().map(|chip| chip.filter).collect();
        assert_eq!(
            filters,
            [
                Filter::Kind,
                Filter::MatchCase,
                Filter::Encoding,
                Filter::Exclude,
                Filter::MinSize,
                Filter::Hidden
            ]
        );
        assert_eq!(chips[0].label, "Files only");
        assert_eq!(chips[3].label, "Not *.o");
        for chip in &chips {
            form.clear_filter(chip.filter);
        }
        assert_eq!(form.chips().len(), 0);
        assert_eq!(
            form,
            self::form(),
            "clearing every chip restores the defaults"
        );
    }
}
