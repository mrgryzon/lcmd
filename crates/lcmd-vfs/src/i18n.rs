//! Translation hooks for text produced by `lcmd-core`.
//!
//! `lcmd-core` has no `GTK`, `GLib` or gettext dependency. Text it produces for the
//! user (policy denials, status sentences, setting labels) goes through the
//! functions here. The application registers the real catalog lookups once at
//! startup with [`set_translator`]; until then, and in every core test, the
//! functions return the English message, so tests do not depend on a locale.
//!
//! The functions have the names and argument orders of their gettext
//! counterparts, so `xgettext`-style extraction (`cargo xtask i18n extract`)
//! finds them in core and app code alike:
//!
//! - [`gettext`]`(msgid)`;
//! - [`pgettext`]`(context, msgid)` for short, ambiguous labels;
//! - [`ngettext`]`(one, other, n)` and [`npgettext`]`(context, one, other, n)`
//!   for counts, where a `{n}` in the message is replaced by the count;
//! - [`n_!`](crate::n_) and [`nc_!`](crate::nc_) mark a string for extraction
//!   where it cannot be translated yet (statics, constant tables); translate it
//!   later with [`gettext`] / [`pgettext`] at the point where it is shown.
//!
//! Messages never concatenate translated fragments. A message with variable
//! parts uses `{name}` placeholders, filled in with [`Fill::fill`] after the
//! lookup, so a translation may reorder them.

use std::fmt::Display;
use std::sync::OnceLock;

/// Catalog lookups provided by the application.
#[derive(Clone, Copy)]
pub struct Translator {
    /// Translation of a message.
    pub gettext: fn(&str) -> String,
    /// Translation of a message with a context.
    pub pgettext: fn(&str, &str) -> String,
    /// Translation of a message with plural forms (singular, plural, count).
    pub ngettext: fn(&str, &str, u32) -> String,
    /// Translation of a message with plural forms and a context.
    pub npgettext: fn(&str, &str, &str, u32) -> String,
}

static TRANSLATOR: OnceLock<Translator> = OnceLock::new();

/// Registers the catalog lookups. Only the first call has an effect.
pub fn set_translator(translator: Translator) {
    let _ = TRANSLATOR.set(translator);
}

static LANGUAGE: OnceLock<String> = OnceLock::new();

/// Registers the language the interface is shown in (a locale name such as
/// `pl` or `pl_PL.UTF-8`), for choices that depend on it (the code page of
/// old ZIP archives). Only the first call has an effect.
pub fn set_language(language: &str) {
    let _ = LANGUAGE.set(language.to_owned());
}

/// The language registered with [`set_language`]; `None` before (and in
/// core tests).
#[must_use]
pub fn language() -> Option<&'static str> {
    LANGUAGE.get().map(String::as_str)
}

/// Marks a message for extraction and evaluates to it unchanged. Translate the
/// value with [`gettext`] where it is displayed.
#[macro_export]
macro_rules! n_ {
    ($msgid:literal) => {
        $msgid
    };
}

/// Like [`n_!`](crate::n_) for a message with a context; evaluates to the
/// message. Translate the value with [`pgettext`] and the same context.
#[macro_export]
macro_rules! nc_ {
    ($context:literal, $msgid:literal) => {
        $msgid
    };
}

/// Like [`n_!`](crate::n_) for the two forms of a message with a count; evaluates
/// to both. Translate them with [`ngettext`].
#[macro_export]
macro_rules! nn_ {
    ($one:literal, $other:literal) => {
        ($one, $other)
    };
}

/// Runs a catalog lookup for `msgid`, or returns the empty string for an empty
/// message without calling it.
///
/// The empty msgid is the header entry of a gettext catalog: looking it up
/// returns the header ("Project-Id-Version: …"), never a translation. An empty
/// message therefore translates to nothing, and callers that have no text for
/// a label pass an empty string instead of looking it up.
fn guarded(msgid: &str, lookup: impl FnOnce() -> String) -> String {
    if msgid.is_empty() {
        String::new()
    } else {
        lookup()
    }
}

/// The translation of `msgid`, or `msgid` itself. An empty `msgid` stays empty.
#[must_use]
pub fn gettext(msgid: &str) -> String {
    guarded(msgid, || {
        let lookup = |msgid: &str| {
            TRANSLATOR
                .get()
                .map_or_else(|| msgid.to_owned(), |t| (t.gettext)(msgid))
        };
        match crate::wording::windows_message(msgid).filter(|_| cfg!(windows)) {
            Some(windows) => crate::wording::translated(msgid, windows, lookup),
            None => lookup(msgid),
        }
    })
}

/// The translation of `msgid` in `context`, or `msgid` itself. An empty
/// `msgid` stays empty.
#[must_use]
pub fn pgettext(context: &str, msgid: &str) -> String {
    guarded(msgid, || {
        TRANSLATOR
            .get()
            .map_or_else(|| msgid.to_owned(), |t| (t.pgettext)(context, msgid))
    })
}

/// The message form for `count`, with every `{n}` replaced by the count. An
/// empty `one` (the lookup key) stays empty.
#[must_use]
pub fn ngettext(one: &str, other: &str, count: u64) -> String {
    let selector = plural_selector(count);
    let text = guarded(one, || {
        let lookup = |one: &str, other: &str| {
            TRANSLATOR.get().map_or_else(
                || (if count == 1 { one } else { other }).to_owned(),
                |t| (t.ngettext)(one, other, selector),
            )
        };
        let Some((windows_one, windows_other)) =
            crate::wording::windows_forms(one).filter(|_| cfg!(windows))
        else {
            return lookup(one, other);
        };
        let text = lookup(windows_one, windows_other);
        if text != windows_one && text != windows_other {
            return text;
        }
        let trash = lookup(one, other);
        if trash == one || trash == other {
            text
        } else {
            trash
        }
    });
    text.replace("{n}", &count.to_string())
}

/// [`ngettext`] with a context.
#[must_use]
pub fn npgettext(context: &str, one: &str, other: &str, count: u64) -> String {
    let selector = plural_selector(count);
    let text = guarded(one, || {
        TRANSLATOR.get().map_or_else(
            || (if count == 1 { one } else { other }).to_owned(),
            |t| (t.npgettext)(context, one, other, selector),
        )
    });
    text.replace("{n}", &count.to_string())
}

/// A 32-bit number that selects the same plural form as `count` in every
/// language rule gettext catalogs use (they depend on `n`, `n % 10`,
/// `n % 100` and `n == 1`; the same trick GNU gettext applies to huge counts).
fn plural_selector(count: u64) -> u32 {
    const FOLD: u64 = 1_000_000;
    u32::try_from(count).unwrap_or_else(|_| u32::try_from(FOLD + count % FOLD).unwrap_or(u32::MAX))
}

/// Replaces `{name}` placeholders in a (translated) message.
pub trait Fill {
    /// Each `{name}` of the message becomes the value of the argument of that
    /// name; unknown placeholders stay as they are.
    #[must_use]
    fn fill(self, args: &[(&str, &dyn Display)]) -> String;
}

impl Fill for String {
    fn fill(self, args: &[(&str, &dyn Display)]) -> String {
        let mut text = self;
        for (name, value) in args {
            let placeholder = format!("{{{name}}}");
            if text.contains(&placeholder) {
                text = text.replace(&placeholder, &value.to_string());
            }
        }
        text
    }
}

impl Fill for &str {
    fn fill(self, args: &[(&str, &dyn Display)]) -> String {
        self.to_owned().fill(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untranslated_messages_are_english() {
        assert_eq!(gettext("Open"), "Open");
        assert_eq!(pgettext("verb", "Open"), "Open");
        assert_eq!(ngettext("{n} file", "{n} files", 1), "1 file");
        assert_eq!(ngettext("{n} file", "{n} files", 5), "5 files");
        assert_eq!(npgettext("c", "{n} file", "{n} files", 0), "0 files");
    }

    #[test]
    fn empty_messages_are_never_looked_up() {
        // The header entry of a catalog is looked up under the empty msgid;
        // the lookup must not run for it.
        assert_eq!(guarded("", || "Project-Id-Version: lcmd".to_owned()), "");
        assert_eq!(guarded("Open", || "Otevřít".to_owned()), "Otevřít");
        assert_eq!(gettext(""), "");
        assert_eq!(pgettext("context", ""), "");
        assert_eq!(ngettext("", "{n} bytes", 1), "");
        assert_eq!(npgettext("context", "", "{n} bytes", 5), "");
    }

    #[test]
    fn placeholders_are_filled_by_name() {
        let name = String::from("a.txt");
        assert_eq!(
            "{count} of {name}, {name}".fill(&[("name", &name), ("count", &3)]),
            "3 of a.txt, a.txt"
        );
        assert_eq!("{other}".fill(&[("name", &1)]), "{other}");
    }

    #[test]
    fn huge_counts_keep_their_plural_class() {
        for count in [4_294_967_296_u64, 4_294_967_301, 10_000_000_021, u64::MAX] {
            let selector = u64::from(plural_selector(count));
            assert_eq!(selector % 100, count % 100);
            assert_ne!(selector, 1);
        }
    }

    #[test]
    fn markers_evaluate_to_the_message() {
        const LABEL: &str = n_!("Label");
        assert_eq!(LABEL, "Label");
        assert_eq!(nc_!("context", "Other"), "Other");
    }
}
