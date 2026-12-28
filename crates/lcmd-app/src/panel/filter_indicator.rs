//! Text of the panel's "filter active" chip and of its status line count.
//!
//! A panel listing can be narrowed by two persistent filters: the pattern
//! filter (Ctrl+F, kept per tab) and the quick filter (Ctrl+S, kept per panel
//! and mirrored on its tabs). Neither is cleared by navigating; the chip stays
//! until both are cleared. The hidden-files toggle is not a filter here.

use lcmd_core::state::tab::QuickFilterMode;

use crate::i18n::{Fill, gettext};

/// Longest filter text put in the chip label; the tooltip keeps the full text.
const LABEL_LIMIT: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indicator {
    pub label: String,
    pub tooltip: String,
}

/// Whether a pattern filter text narrows the listing. The empty text and a
/// lone `*` match every name.
#[must_use]
pub fn pattern_active(source: &str) -> bool {
    !matches!(source.trim(), "" | "*")
}

fn mode_name(mode: QuickFilterMode) -> String {
    // Translators: how a quick filter matches names; shown in parentheses
    // after "Quick filter".
    match mode {
        QuickFilterMode::StartsWith => gettext("starts with"),
        QuickFilterMode::EndsWith => gettext("ends with"),
        QuickFilterMode::Contains => gettext("contains"),
        QuickFilterMode::Regex => gettext("regular expression"),
    }
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= LABEL_LIMIT {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(LABEL_LIMIT - 1).collect();
    short.push('…');
    short
}

/// The chip for the given filters, or `None` while the listing is unfiltered.
/// An invalid quick-filter expression leaves the listing unfiltered, so it
/// does not count.
#[must_use]
pub fn describe(
    pattern: &str,
    quick: &str,
    mode: QuickFilterMode,
    quick_invalid: bool,
) -> Option<Indicator> {
    let pattern = pattern_active(pattern).then_some(pattern.trim());
    let quick = (!quick.is_empty() && !quick_invalid).then_some(quick);
    let mut shown = Vec::new();
    let mut tips = Vec::new();
    if let Some(pattern) = pattern {
        shown.push(shorten(pattern));
        tips.push(gettext("Pattern filter: {pattern}").fill(&[("pattern", &pattern)]));
    }
    if let Some(quick) = quick {
        shown.push(shorten(quick));
        // Translators: {mode} is "starts with", "ends with", "contains" or
        // "regular expression"; {text} is what the user typed.
        tips.push(
            gettext("Quick filter ({mode}): {text}")
                .fill(&[("mode", &mode_name(mode)), ("text", &quick)]),
        );
    }
    if shown.is_empty() {
        return None;
    }
    tips.push(gettext("Click to edit, × to clear"));
    Some(Indicator {
        // Translators: {filters} is the active filter texts, joined by " · ".
        label: gettext("Filter: {filters}").fill(&[("filters", &shown.join(" · "))]),
        tooltip: tips.join("\n"),
    })
}

/// The chip of a panel that lists search results (same look as the filter
/// chip). `name` is the name pattern, `regex` tells how to read it, `content`
/// the searched text (empty for none) and `roots` the searched folders.
#[must_use]
pub fn describe_search(name: &str, regex: bool, content: &str, roots: &str) -> Indicator {
    let name = name.trim();
    let shown_name = match (name.is_empty(), regex) {
        (true, _) => "*".to_owned(),
        (false, true) => format!("/{name}/"),
        (false, false) => name.to_owned(),
    };
    let mut shown = shorten(&shown_name);
    let shown_pattern = if name.is_empty() { "*" } else { name };
    // Translators: {pattern} is the file name pattern of a search.
    let mut tips = vec![if regex {
        gettext("Name (regular expression): {pattern}").fill(&[("pattern", &shown_pattern)])
    } else {
        gettext("Name (glob): {pattern}").fill(&[("pattern", &shown_pattern)])
    }];
    if !content.is_empty() {
        // Translators: appended to the search name pattern in the chip;
        // {text} is the searched text.
        shown.push_str(&gettext(" · contains {text}").fill(&[("text", &shorten(content))]));
        tips.push(gettext("Contains: {text}").fill(&[("text", &content)]));
    }
    // Translators: {folders} is the list of searched folders.
    tips.push(gettext("In: {folders}").fill(&[("folders", &roots)]));
    tips.push(gettext("Click to edit the search, × to leave the results"));
    Indicator {
        // Translators: {pattern} is the search name pattern, possibly with
        // the searched text.
        label: gettext("Search results: {pattern}").fill(&[("pattern", &shown)]),
        tooltip: tips.join("\n"),
    }
}

/// The count in the status line, `(N shown)` or, while filtered,
/// `(N of M shown, filtered)`.
#[must_use]
pub fn shown_text(visible: usize, total: usize, filtered: bool) -> String {
    if filtered {
        gettext("({visible} of {total} shown, filtered)")
            .fill(&[("visible", &visible), ("total", &total)])
    } else {
        gettext("({visible} shown)").fill(&[("visible", &visible)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_all_patterns_are_not_filters() {
        assert!(!pattern_active(""));
        assert!(!pattern_active(" * "));
        assert!(pattern_active("*.rs"));
        assert!(pattern_active("(?i)*"));
    }

    #[test]
    fn unfiltered_has_no_chip() {
        assert_eq!(describe("", "", QuickFilterMode::Contains, false), None);
        assert_eq!(describe("*", "", QuickFilterMode::Contains, false), None);
        assert_eq!(describe("", "(", QuickFilterMode::Regex, true), None);
    }

    #[test]
    fn chip_shows_pattern_and_quick_text() {
        let chip = describe("*.rs", "", QuickFilterMode::Contains, false).unwrap();
        assert_eq!(chip.label, "Filter: *.rs");
        assert!(chip.tooltip.starts_with("Pattern filter: *.rs"));
        let chip = describe("", "al", QuickFilterMode::StartsWith, false).unwrap();
        assert_eq!(chip.label, "Filter: al");
        assert!(chip.tooltip.contains("Quick filter (starts with): al"));
        let chip = describe("*.rs", "main", QuickFilterMode::EndsWith, false).unwrap();
        assert_eq!(chip.label, "Filter: *.rs · main");
    }

    #[test]
    fn long_text_is_shortened_in_the_label_only() {
        let long = "a".repeat(80);
        let chip = describe(&long, "", QuickFilterMode::Contains, false).unwrap();
        assert_eq!(chip.label.chars().count(), "Filter: ".len() + LABEL_LIMIT);
        assert!(chip.label.ends_with('…'));
        assert!(chip.tooltip.contains(&long));
    }

    #[test]
    fn search_chip_names_pattern_content_and_folder() {
        let chip = describe_search("*.rs", false, "", "/src");
        assert_eq!(chip.label, "Search results: *.rs");
        assert!(chip.tooltip.contains("In: /src"));
        assert!(chip.tooltip.ends_with("× to leave the results"));
        assert_eq!(
            describe_search("^a", true, "", "/").label,
            "Search results: /^a/"
        );
        assert_eq!(
            describe_search("", false, "todo", "/").label,
            "Search results: * · contains todo"
        );
        let long = "x".repeat(80);
        let chip = describe_search(&long, false, "", "/");
        assert!(chip.label.ends_with('…') && chip.tooltip.contains(&long));
    }

    #[test]
    fn shown_count_is_explicit_when_filtered() {
        assert_eq!(shown_text(3, 3, false), "(3 shown)");
        assert_eq!(shown_text(12, 340, true), "(12 of 340 shown, filtered)");
    }
}
