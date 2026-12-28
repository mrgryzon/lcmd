//! Pure matching, ranking and recent-command logic of the command palette.
//!
//! Queries match case-insensitively as a subsequence of a command's label
//! (or, failing that, of "category label"). Whitespace in the query is
//! ignored. Matches that start words, continue a run of matched characters or
//! begin the label score higher, so `nt` finds "New tab" before "Insert path".
//!
//! With similar terms on ([`rank_with`]) commands are also found by synonyms
//! and, in a language other than English, by their English names. The tiers,
//! best first: the whole title typed exactly; the subsequence match on the
//! title (as above); the English title; the words of a search term or of the
//! title (every query word must match, as a word prefix); the category. A
//! lower tier never outranks a higher one.

/// Largest number of recently used commands that is remembered.
pub const MAX_RECENT: usize = 8;

/// A command as listed by the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub label: String,
    pub category: String,
    /// Search terms (synonyms), lowercase; see [`crate::palette_terms`].
    pub keywords: Vec<String>,
    /// The English title when the interface is in another language and the
    /// title differs; empty otherwise.
    pub english_label: String,
    /// Lowercase words of the label and the English label.
    words: Vec<String>,
}

impl Item {
    /// An item without search terms.
    #[must_use]
    pub fn new(id: &str, label: &str, category: &str) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            category: category.to_owned(),
            keywords: Vec::new(),
            english_label: String::new(),
            words: split_words(label),
        }
    }

    /// Add the search terms and the English title (ignored when it is the
    /// label). Lowercases and splits once, so ranking does not repeat it.
    #[must_use]
    pub fn with_terms(mut self, keywords: Vec<String>, english_label: &str) -> Self {
        self.keywords = keywords
            .into_iter()
            .map(|term| term.to_lowercase())
            .collect();
        if english_label.to_lowercase() != self.label.to_lowercase() {
            english_label.clone_into(&mut self.english_label);
            self.words.extend(split_words(english_label));
        }
        self
    }
}

fn split_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// A matched item: its index in the input, a score (higher is better) and
/// the character positions to highlight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub index: usize,
    pub score: i32,
    pub label_positions: Vec<usize>,
    pub category_positions: Vec<usize>,
    /// Whether the item was listed because it is a recent command (empty query).
    pub recent: bool,
    /// Why the item matched when the label does not show it: the search term
    /// or the English title.
    pub hint: Option<String>,
}

const MATCH: i32 = 10;
const CONSECUTIVE: i32 = 30;
const WORD_START: i32 = 20;
const LABEL_START: i32 = 12;
const GAP: i32 = 1;
const LABEL_BONUS: i32 = 1000;

fn is_word_start(chars: &[char], at: usize) -> bool {
    at == 0
        || !chars[at - 1].is_alphanumeric()
        || (chars[at - 1].is_lowercase() && chars[at].is_uppercase())
}

/// Best subsequence match of `needle` (already lowercase, no whitespace) in
/// `text`: the score and matched character positions.
#[must_use]
pub fn fuzzy(needle: &[char], text: &str) -> Option<(i32, Vec<usize>)> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let (n, m) = (needle.len(), chars.len());
    if n == 0 || n > m {
        return None;
    }
    // best[i][j]: best score with needle[i] matched at text position j.
    let mut best = vec![vec![i32::MIN; m]; n];
    let mut from = vec![vec![usize::MAX; m]; n];
    for j in 0..m {
        if lower[j] != needle[0] {
            continue;
        }
        let mut score = MATCH;
        if is_word_start(&chars, j) {
            score += WORD_START;
        }
        if j == 0 {
            score += LABEL_START;
        }
        best[0][j] = score - GAP * i32::try_from(j.min(10) / 2).unwrap_or(5);
    }
    for i in 1..n {
        for j in i..m {
            if lower[j] != needle[i] {
                continue;
            }
            let mut base = MATCH;
            if is_word_start(&chars, j) {
                base += WORD_START;
            }
            for k in (i - 1)..j {
                if best[i - 1][k] == i32::MIN {
                    continue;
                }
                let gap = j - k - 1;
                let mut score = best[i - 1][k] + base;
                if gap == 0 {
                    score += CONSECUTIVE;
                } else {
                    score -= GAP * i32::try_from(gap.min(20)).unwrap_or(20);
                }
                if score > best[i][j] {
                    best[i][j] = score;
                    from[i][j] = k;
                }
            }
        }
    }
    let (mut j, score) = (0..m)
        .filter(|&j| best[n - 1][j] != i32::MIN)
        .map(|j| (j, best[n - 1][j]))
        .max_by_key(|&(j, score)| (score, std::cmp::Reverse(j)))?;
    let mut positions = vec![0; n];
    for i in (0..n).rev() {
        positions[i] = j;
        j = from[i][j];
    }
    Some((score, positions))
}

fn needle(query: &str) -> Vec<char> {
    query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn match_label(needle: &[char], label: &str) -> Option<(i32, Vec<usize>)> {
    let (score, positions) = fuzzy(needle, label)?;
    Some((score + LABEL_BONUS, positions))
}

fn match_category(
    needle: &[char],
    label: &str,
    category: &str,
) -> Option<(i32, Vec<usize>, Vec<usize>)> {
    let category_len = category.chars().count();
    let combined = format!("{category} {label}");
    let (score, positions) = fuzzy(needle, &combined)?;
    let (category_positions, label_positions) = positions.into_iter().fold(
        (Vec::new(), Vec::new()),
        |(mut category_positions, mut label_positions), position| {
            if position < category_len {
                category_positions.push(position);
            } else if position > category_len {
                label_positions.push(position - category_len - 1);
            }
            (category_positions, label_positions)
        },
    );
    Some((score, label_positions, category_positions))
}

/// Match one item against a query, or `None` when it does not match.
#[must_use]
pub fn match_item(
    query: &str,
    label: &str,
    category: &str,
) -> Option<(i32, Vec<usize>, Vec<usize>)> {
    let needle = needle(query);
    if let Some((score, positions)) = match_label(&needle, label) {
        return Some((score, positions, Vec::new()));
    }
    match_category(&needle, label, category)
}

// Score bands of the similar-terms ranking: each band is above everything the
// next one can reach (a subsequence score stays far below `TIER_STEP`).
const TIER_STEP: i32 = 20_000;
const EXACT_TITLE: i32 = 5 * TIER_STEP;
const LABEL_TIER: i32 = 4 * TIER_STEP;
/// The whole query is a search term: above every label subsequence match.
const EXACT_TERM: i32 = LABEL_TIER + TIER_STEP / 2;
const ENGLISH_TIER: i32 = 3 * TIER_STEP;
const TERM_TIER: i32 = 2 * TIER_STEP;
/// Exact English title, within [`ENGLISH_TIER`].
const ENGLISH_EXACT: i32 = TIER_STEP / 2;
const TERM_EXACT: i32 = 30;
const TERM_WORD: i32 = 20;
const TITLE_WORD: i32 = 10;

fn squeeze(text: &str) -> Vec<char> {
    needle(text)
}

/// Every query word (at least two letters) must be a word prefix of a term or
/// of a title word; the score prefers whole terms. The first matched term is
/// the hint.
fn match_terms(query_words: &[String], item: &Item) -> Option<(i32, Option<String>)> {
    if query_words.is_empty() || query_words.iter().any(|word| word.chars().count() < 2) {
        return None;
    }
    let mut total = 0;
    let mut hint = None;
    for word in query_words {
        let mut best: Option<(i32, Option<&str>)> = None;
        for term in &item.keywords {
            let score = if term == word {
                TERM_EXACT
            } else if term
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w.starts_with(word.as_str()))
            {
                TERM_WORD
            } else {
                continue;
            };
            if best.is_none_or(|(known, _)| score > known) {
                best = Some((score, Some(term)));
            }
        }
        if best.is_none() && item.words.iter().any(|w| w.starts_with(word.as_str())) {
            best = Some((TITLE_WORD, None));
        }
        let (score, term) = best?;
        total += score;
        if hint.is_none() {
            hint = term.map(str::to_owned);
        }
    }
    Some((total, hint))
}

/// Rank one item with similar terms: the best tier it reaches.
fn match_similar(needle: &[char], whole: &str, query_words: &[String], item: &Item) -> Option<Hit> {
    let hit = |score, label_positions, category_positions, hint| Hit {
        index: 0,
        score,
        label_positions,
        category_positions,
        recent: false,
        hint,
    };
    if squeeze(&item.label) == *needle {
        let all = (0..item.label.chars().count()).collect();
        return Some(hit(EXACT_TITLE, all, Vec::new(), None));
    }
    if !whole.is_empty()
        && let Some(term) = item.keywords.iter().find(|term| term.as_str() == whole)
    {
        return Some(hit(EXACT_TERM, Vec::new(), Vec::new(), Some(term.clone())));
    }
    if let Some((score, positions)) = match_label(needle, &item.label) {
        return Some(hit(LABEL_TIER + score, positions, Vec::new(), None));
    }
    if !item.english_label.is_empty() {
        let english = item.english_label.clone();
        if squeeze(&english) == *needle {
            return Some(hit(
                ENGLISH_TIER + ENGLISH_EXACT,
                Vec::new(),
                Vec::new(),
                Some(english),
            ));
        }
        if let Some((score, _)) = fuzzy(needle, &english) {
            return Some(hit(
                ENGLISH_TIER + score,
                Vec::new(),
                Vec::new(),
                Some(english),
            ));
        }
    }
    if let Some((score, term)) = match_terms(query_words, item) {
        return Some(hit(TERM_TIER + score, Vec::new(), Vec::new(), term));
    }
    let (score, label_positions, category_positions) =
        match_category(needle, &item.label, &item.category)?;
    Some(hit(score, label_positions, category_positions, None))
}

/// The palette list for `query`: best matches first (ties keep the input
/// order). An empty query lists the recent commands first, most recent first,
/// then every other command in input order.
#[must_use]
pub fn rank(query: &str, items: &[Item], recent: &[String]) -> Vec<Hit> {
    rank_with(query, items, recent, false)
}

/// [`rank`], and with `similar` also by search terms and English titles (see
/// the module documentation for the tiers). Without `similar` the result is
/// exactly that of [`rank`].
#[must_use]
pub fn rank_with(query: &str, items: &[Item], recent: &[String], similar: bool) -> Vec<Hit> {
    if needle(query).is_empty() {
        let mut hits = Vec::with_capacity(items.len());
        let mut listed = vec![false; items.len()];
        for id in recent {
            if let Some(index) = items.iter().position(|item| item.id == *id)
                && !listed[index]
            {
                listed[index] = true;
                hits.push(plain(index, true));
            }
        }
        hits.extend(
            (0..items.len())
                .filter(|&i| !listed[i])
                .map(|i| plain(i, false)),
        );
        return hits;
    }
    let needle = needle(query);
    let whole = query.trim().to_lowercase();
    let query_words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut hits: Vec<Hit> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            if similar {
                let hit = match_similar(&needle, &whole, &query_words, item)?;
                return Some(Hit { index, ..hit });
            }
            let (score, label_positions, category_positions) =
                match_item(query, &item.label, &item.category)?;
            Some(Hit {
                index,
                score,
                label_positions,
                category_positions,
                recent: false,
                hint: None,
            })
        })
        .collect();
    hits.sort_by_key(|hit| (std::cmp::Reverse(hit.score), hit.index));
    hits
}

fn plain(index: usize, recent: bool) -> Hit {
    Hit {
        index,
        score: 0,
        label_positions: Vec::new(),
        category_positions: Vec::new(),
        recent,
        hint: None,
    }
}

/// Record `id` as the most recently used command: moved to the front,
/// duplicates removed, list capped at [`MAX_RECENT`].
pub fn push_recent(recent: &mut Vec<String>, id: &str) {
    recent.retain(|existing| existing != id);
    recent.insert(0, id.to_owned());
    recent.truncate(MAX_RECENT);
}

/// Index of the row to select after moving `delta` rows from `current` in a
/// list of `len` rows, clamped at both ends.
#[must_use]
pub fn move_selection(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    current.saturating_add_signed(delta).min(len - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, label: &str, category: &str) -> Item {
        Item::new(id, label, category)
    }

    fn items() -> Vec<Item> {
        vec![
            item("a", "Copy", "File operations"),
            item("b", "Copy to clipboard", "Clipboard"),
            item("c", "New tab", "Tabs"),
            item("d", "Insert path", "Terminal and command line"),
            item("e", "Close tab", "Tabs"),
            item("f", "Rename", "File operations"),
        ]
    }

    fn ids(hits: &[Hit], items: &[Item]) -> Vec<String> {
        hits.iter().map(|hit| items[hit.index].id.clone()).collect()
    }

    #[test]
    fn matching_is_case_insensitive_and_subsequence() {
        assert!(match_item("COPY", "Copy to clipboard", "Clipboard").is_some());
        assert!(match_item("ctc", "Copy to clipboard", "Clipboard").is_some());
        assert!(match_item("zz", "Copy", "File operations").is_none());
        assert!(match_item("yopc", "Copy", "File operations").is_none());
        assert!(match_item("new  tab", "New tab", "Tabs").is_some());
    }

    #[test]
    fn prefix_and_word_start_matches_rank_first() {
        let items = items();
        let hits = rank("co", &items, &[]);
        // "Copy" and "Copy to clipboard" start with "co"; "Close tab"/"Rename
        // inline" only contain the letters.
        assert_eq!(ids(&hits, &items)[..2], ["a", "b"]);
        let hits = rank("nt", &items, &[]);
        assert_eq!(ids(&hits, &items)[0], "c");
        let hits = rank("tab", &items, &[]);
        assert_eq!(ids(&hits, &items), ["c", "e"]);
    }

    #[test]
    fn consecutive_runs_beat_scattered_letters() {
        let items = vec![
            item("x", "Select all", "Selection"),
            item("y", "Sort by element", "Display"),
        ];
        let hits = rank("sel", &items, &[]);
        assert_eq!(ids(&hits, &items)[0], "x");
    }

    #[test]
    fn a_contiguous_run_beats_scattered_word_start() {
        let items = vec![
            item("s", "Shell (full size)", "Terminal"),
            item("c", "Clear selection", "Selection"),
        ];
        let hits = rank("sel", &items, &[]);
        assert_eq!(ids(&hits, &items), ["c", "s"]);
    }

    #[test]
    fn category_matches_come_after_label_matches() {
        let items = items();
        let hits = rank("tabs", &items, &[]);
        let order = ids(&hits, &items);
        assert_eq!(order, ["c", "e"]);
        // "tabs" is not in the labels, so both are category matches.
        assert!(hits.iter().all(|hit| !hit.category_positions.is_empty()));
        // A label match always outranks a category-only match.
        let hits = rank("file", &items, &[]);
        assert_eq!(hits.len(), 2);
        let mixed = vec![item("p", "File", "Other"), item("q", "Open", "File things")];
        let hits = rank("file", &mixed, &[]);
        assert_eq!(ids(&hits, &mixed), ["p", "q"]);
    }

    #[test]
    fn highlight_positions_point_at_matched_characters() {
        let (_, positions, _) = match_item("nt", "New tab", "Tabs").unwrap();
        assert_eq!(positions, [0, 4]);
        // Category matches highlight the category and the label separately.
        let (_, label, category) = match_item("tabsnew", "New tab", "Tabs").unwrap();
        assert_eq!((label, category), (vec![0, 1, 2], vec![0, 1, 2, 3]));
    }

    #[test]
    fn empty_query_lists_recent_first_then_registry_order() {
        let items = items();
        let recent = vec!["e".to_owned(), "zzz".to_owned(), "b".to_owned()];
        let hits = rank("  ", &items, &recent);
        assert_eq!(ids(&hits, &items), ["e", "b", "a", "c", "d", "f"]);
        assert!(hits[0].recent && hits[1].recent && !hits[2].recent);
    }

    #[test]
    fn recent_list_is_most_recent_first_unique_and_capped() {
        let mut recent = Vec::new();
        for id in ["a", "b", "c", "a"] {
            push_recent(&mut recent, id);
        }
        assert_eq!(recent, ["a", "c", "b"]);
        for n in 0..20 {
            push_recent(&mut recent, &format!("id{n}"));
        }
        assert_eq!(recent.len(), MAX_RECENT);
        assert_eq!(recent[0], "id19");
    }

    fn terms(item: Item, keywords: &[&str], english: &str) -> Item {
        item.with_terms(keywords.iter().map(|k| (*k).to_owned()).collect(), english)
    }

    fn similar_items() -> Vec<Item> {
        vec![
            terms(
                item("copy", "Copy", "File operations"),
                &["cp", "duplicate"],
                "Copy",
            ),
            terms(
                item("prefs", "Preferences", "Application"),
                &["settings", "options", "configuration", "config"],
                "Preferences",
            ),
            terms(
                item("mkdir", "New folder", "File operations"),
                &["mkdir", "create directory", "make directory"],
                "New folder",
            ),
            terms(
                item("rm", "Delete", "File operations"),
                &["remove", "rm", "erase"],
                "Delete",
            ),
            terms(
                item("settings-page", "Settings page", "Application"),
                &[],
                "Settings page",
            ),
        ]
    }

    fn similar_ids(query: &str, items: &[Item]) -> Vec<String> {
        ids(&rank_with(query, items, &[], true), items)
    }

    #[test]
    fn synonyms_find_the_command_and_show_the_term() {
        let items = similar_items();
        for query in ["config", "options", "setup", "conf"] {
            let hits = rank_with(query, &items, &[], true);
            let found = hits.iter().find(|hit| items[hit.index].id == "prefs");
            if query == "setup" {
                assert!(found.is_none(), "setup is not a listed term");
            } else {
                let hint = found.unwrap_or_else(|| panic!("{query}")).hint.clone();
                assert!(hint.is_some(), "{query} names the matched term");
            }
        }
        let hits = rank_with("settings", &items, &[], true);
        let prefs = hits
            .iter()
            .find(|hit| items[hit.index].id == "prefs")
            .unwrap();
        assert_eq!(prefs.hint.as_deref(), Some("settings"));
        assert!(
            prefs.label_positions.is_empty(),
            "only label matches highlight"
        );
        assert!(similar_ids("mkdir", &items).contains(&"mkdir".to_owned()));
        assert!(similar_ids("rm", &items).contains(&"rm".to_owned()));
    }

    #[test]
    fn a_whole_search_term_beats_weak_title_matches() {
        let items = vec![
            terms(item("ren", "Rename", "Files"), &["mv"], "Rename"),
            terms(item("rm", "Delete", "Files"), &["rm", "remove"], "Delete"),
            terms(
                item("rmx", "Remove duplicates", "Files"),
                &[],
                "Remove duplicates",
            ),
        ];
        let hits = rank_with("  RM ", &items, &[], true);
        assert_eq!(ids(&hits, &items)[0], "rm");
        assert_eq!(hits[0].hint.as_deref(), Some("rm"));
        // An exact title still comes first.
        let items = vec![
            terms(item("t", "Rm", "Files"), &[], "Rm"),
            terms(item("k", "Delete", "Files"), &["rm"], "Delete"),
        ];
        assert_eq!(similar_ids("rm", &items), ["t", "k"]);
    }

    #[test]
    fn exact_title_beats_everything() {
        let items = similar_items();
        // "settings" is a whole term of Preferences, so it comes before the
        // plain title match on "Settings page".
        assert_eq!(
            similar_ids("settings", &items)[..2],
            ["prefs", "settings-page"]
        );
        // Case and spaces do not matter for an exact title.
        assert_eq!(similar_ids("NEW  folder", &items)[0], "mkdir");
        let hits = rank_with("Copy", &items, &[], true);
        assert_eq!(hits[0].score, EXACT_TITLE);
    }

    #[test]
    fn title_match_outranks_term_match() {
        let items = vec![
            terms(item("a", "Make links", "Files"), &["symlink"], "Make links"),
            terms(item("b", "Archive", "Files"), &["make archive"], "Archive"),
        ];
        let hits = rank_with("make", &items, &[], true);
        assert_eq!(ids(&hits, &items), ["a", "b"]);
        assert!(hits[0].hint.is_none() && hits[1].hint.as_deref() == Some("make archive"));
    }

    #[test]
    fn english_title_is_found_after_the_translated_title() {
        let items = vec![
            terms(
                item("a", "Ustawienia", "Aplikacja"),
                &["opcje"],
                "Preferences",
            ),
            terms(item("b", "Preferencje ogólne", "Aplikacja"), &[], "General"),
            terms(item("c", "Kopiuj", "Pliki"), &[], "Copy"),
        ];
        let hits = rank_with("prefer", &items, &[], true);
        // The translated "Preferencje ogólne" matches in its own label first.
        assert_eq!(ids(&hits, &items), ["b", "a"]);
        assert_eq!(hits[1].hint.as_deref(), Some("Preferences"));
        // The exact English title lists the command; Polish exact stays first.
        assert_eq!(similar_ids("Copy", &items), ["c"]);
        assert_eq!(similar_ids("kopiuj", &items), ["c"]);
        assert_eq!(similar_ids("opcje", &items), ["a"]);
    }

    #[test]
    fn every_query_word_must_match_a_term_or_title_word() {
        let items = similar_items();
        assert_eq!(similar_ids("make dir", &items), ["mkdir"]);
        assert_eq!(similar_ids("new director", &items), ["mkdir"]);
        assert_eq!(similar_ids("make zzz", &items), Vec::<String>::new());
        // One-letter words never match terms.
        assert!(!similar_ids("remove x", &items).contains(&"rm".to_owned()));
    }

    #[test]
    fn category_matches_come_last() {
        let items = vec![
            terms(item("a", "Open", "Settings group"), &[], "Open"),
            terms(
                item("b", "Preferences", "Application"),
                &["settings"],
                "Preferences",
            ),
        ];
        assert_eq!(similar_ids("settings", &items), ["b", "a"]);
    }

    #[test]
    fn without_similar_terms_the_result_is_the_old_one() {
        let items = similar_items();
        for query in ["settings", "copy", "co", "rm", "mkdir", "new folder", "xx"] {
            assert_eq!(
                rank_with(query, &items, &[], false),
                rank(query, &items, &[]),
                "{query}"
            );
        }
        assert!(
            rank("settings", &items, &[])
                .iter()
                .all(|hit| items[hit.index].id != "prefs")
        );
        assert_eq!(rank("mkdir", &items, &[]), Vec::new());
    }

    #[test]
    fn empty_query_ignores_the_similar_flag() {
        let items = similar_items();
        assert_eq!(rank_with(" ", &items, &[], true), rank(" ", &items, &[]));
    }

    #[test]
    fn selection_movement_clamps() {
        assert_eq!(move_selection(0, 5, -1), 0);
        assert_eq!(move_selection(3, 5, 1), 4);
        assert_eq!(move_selection(4, 5, 1), 4);
        assert_eq!(move_selection(1, 5, -8), 0);
        assert_eq!(move_selection(1, 5, 8), 4);
        assert_eq!(move_selection(0, 0, 1), 0);
    }
}
