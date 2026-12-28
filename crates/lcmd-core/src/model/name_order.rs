//! The order of names wherever people read a list of them: panels, search
//! results, Synchronize and so on.
//!
//! A [`NameOrder`] says whether upper and lower case are told apart and whether
//! the rules of a language apply (`ł` next to `l`, not after `z`). It is a
//! value: whoever sorts is given one (a [`crate::SortSpec`] carries it), so
//! tests choose the language they test. The app registers the user's with
//! [`NameOrder::set_current`].
//!
//! [`NameOrder::compare`] may find two different names equal (`A` and `a`, a
//! composed and a decomposed `é`, `f1` and `f01`): [`NameOrder::compare_names`]
//! then orders them by their bytes, which makes the order total.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, RwLock};

use icu_collator::options::{CollatorOptions, Strength};
use icu_collator::preferences::CollationNumericOrdering;
use icu_collator::{Collator, CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;

use crate::sort::natural_compare_str;

/// How names are compared, see the module.
#[derive(Clone)]
pub struct NameOrder {
    ignore_case: bool,
    language: Option<Arc<Language>>,
}

struct Language {
    tag: String,
    /// Digits one by one.
    plain: CollatorBorrowed<'static>,
    /// Runs of digits by their value.
    numeric: CollatorBorrowed<'static>,
}

/// What [`NameOrder::key`] made of a name: comparing two keys of one order is
/// the same as comparing the names with [`NameOrder::compare`].
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameKey<'a> {
    /// The text itself, folded where case is ignored (no language rules).
    Text(Cow<'a, str>),
    /// The collation key of the language.
    Language(Vec<u8>),
}

static CURRENT: RwLock<Option<NameOrder>> = RwLock::new(None);

impl NameOrder {
    /// The order with these two choices. `locale` is a locale name (`pl_PL.UTF-8`,
    /// `pl-PL`); `None`, `C` and `POSIX` mean no language rules.
    #[must_use]
    pub fn new(ignore_case: bool, locale: Option<&str>) -> Self {
        Self {
            ignore_case,
            language: locale
                .and_then(crate::platform::locale::language_tag)
                .and_then(|tag| Language::load(tag, ignore_case))
                .map(Arc::new),
        }
    }

    /// The order of the user, as registered with [`NameOrder::set_current`];
    /// before that case is ignored and no language rules apply.
    #[must_use]
    pub fn current() -> Self {
        CURRENT
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| Self::new(true, None))
    }

    /// Registers the order of the user. The sorted listings of an
    /// [`crate::AppState`] follow with [`crate::Msg::SetNameOrder`].
    pub fn set_current(order: Self) {
        *CURRENT
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(order);
    }

    #[must_use]
    pub fn ignores_case(&self) -> bool {
        self.ignore_case
    }

    /// The language tag of the rules, `None` without any.
    #[must_use]
    pub fn language(&self) -> Option<&str> {
        self.language
            .as_deref()
            .map(|language| language.tag.as_str())
    }

    /// Compares two names as text; with `natural`, numbers by value. Different
    /// names can be equal.
    #[must_use]
    pub fn compare(&self, left: &str, right: &str, natural: bool) -> Ordering {
        match &self.language {
            Some(language) => language.collator(natural).compare(left, right),
            None => natural_compare_str(left, right, natural, !self.ignore_case),
        }
    }

    /// [`NameOrder::compare`] with a total order: names it finds equal are
    /// ordered by their bytes.
    #[must_use]
    pub fn compare_names(
        &self,
        left: impl AsRef<OsStr>,
        right: impl AsRef<OsStr>,
        natural: bool,
    ) -> Ordering {
        let (left, right) = (left.as_ref(), right.as_ref());
        // Names are valid UTF-8 nearly always: `to_str` is a plain validation,
        // where the lossy conversion walks the bytes chunk by chunk.
        let result = match (left.to_str(), right.to_str()) {
            (Some(left), Some(right)) => self.compare(left, right, natural),
            _ => self.compare(&left.to_string_lossy(), &right.to_string_lossy(), natural),
        };
        result.then_with(|| left.cmp(right))
    }

    /// Compares two paths folder by folder, each name with
    /// [`NameOrder::compare_names`]: a folder's content stays together and
    /// follows it. Numbers by value.
    #[must_use]
    pub fn compare_paths(&self, left: &Path, right: &Path) -> Ordering {
        let mut right_parts = right.components();
        for left_part in left.components() {
            let Some(right_part) = right_parts.next() else {
                return Ordering::Greater;
            };
            let order = self.compare_names(left_part.as_os_str(), right_part.as_os_str(), true);
            if order != Ordering::Equal {
                return order;
            }
        }
        if right_parts.next().is_some() {
            Ordering::Less
        } else {
            Ordering::Equal
        }
    }

    /// The key of `text`, to be computed once per name before a sort.
    #[must_use]
    pub fn key<'a>(&self, text: Cow<'a, str>, natural: bool) -> NameKey<'a> {
        if let Some(language) = &self.language {
            let mut key = Vec::with_capacity(text.len() * 2 + 8);
            let Ok(()) = language
                .collator(natural)
                .write_sort_key_to(&text, &mut key);
            return NameKey::Language(key);
        }
        NameKey::Text(if !self.ignore_case {
            text
        } else if natural {
            // The natural comparison folds character by character.
            Cow::Owned(
                text.chars()
                    .map(|c| c.to_lowercase().next().unwrap_or(c))
                    .collect(),
            )
        } else {
            Cow::Owned(text.to_lowercase())
        })
    }

    /// Compares two keys of [`NameOrder::key`] made by this order with the same
    /// `natural`.
    #[must_use]
    pub fn compare_keys(left: &NameKey<'_>, right: &NameKey<'_>, natural: bool) -> Ordering {
        match (left, right) {
            (NameKey::Text(left), NameKey::Text(right)) if natural => {
                natural_compare_str(left, right, true, true)
            }
            _ => left.cmp(right),
        }
    }
}

impl Language {
    /// `None` when the data cannot be loaded (the compiled data has a root
    /// order for every language, so only a broken tag).
    fn load(tag: String, ignore_case: bool) -> Option<Self> {
        let locale: Locale = tag.parse().ok()?;
        let mut options = CollatorOptions::default();
        // Secondary: accents count, case does not.
        options.strength = Some(if ignore_case {
            Strength::Secondary
        } else {
            Strength::Tertiary
        });
        let collator = |numeric| {
            let mut preferences = CollatorPreferences::from(&locale);
            preferences.numeric_ordering = Some(numeric);
            Collator::try_new(preferences, options).ok()
        };
        Some(Self {
            plain: collator(CollationNumericOrdering::False)?,
            numeric: collator(CollationNumericOrdering::True)?,
            tag,
        })
    }

    fn collator(&self, natural: bool) -> &CollatorBorrowed<'static> {
        if natural { &self.numeric } else { &self.plain }
    }
}

impl PartialEq for NameOrder {
    fn eq(&self, other: &Self) -> bool {
        self.ignore_case == other.ignore_case && self.language() == other.language()
    }
}

impl Eq for NameOrder {}

impl fmt::Debug for NameOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NameOrder")
            .field("ignore_case", &self.ignore_case)
            .field("language", &self.language())
            .finish()
    }
}

#[cfg(test)]
#[path = "name_order_tests.rs"]
mod tests;
