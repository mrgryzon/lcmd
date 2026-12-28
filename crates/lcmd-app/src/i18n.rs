//! Interface language: gettext set-up, the translation lookups and the list of
//! available languages.
//!
//! All user-visible text goes through the functions re-exported from
//! [`lcmd_core::i18n`] (`gettext`, `pgettext`, `ngettext`, `npgettext`,
//! `Fill::fill`); [`init`] connects them to the catalogs (`<lang>.mo`, text
//! domain `lcmd`) before GTK starts, so the Blueprint templates (`_("…")`) are
//! translated by GtkBuilder through the same catalogs.
//!
//! Where the catalogs are (first match wins):
//!
//! 1. `LCMD_LOCALE_DIR`, if set (development and tests);
//! 2. `<prefix>/share/locale/<lang>/LC_MESSAGES/lcmd.mo`, with `<prefix>` the
//!    parent of the directory holding the executable, when that directory holds
//!    at least one catalog (installed packages, the AppImage, Flatpak and the
//!    MSI all have that layout; `cargo xtask i18n compile` fills it for
//!    packaging);
//! 3. the catalogs the build itself compiled from `po/` into
//!    `$OUT_DIR/locale` (`build.rs`): a build from the repository (`cargo build`,
//!    `cargo run`, an IDE launch configuration) has its translations without an
//!    extra step. A package built with `LCMD_PACKAGE_BUILD` set holds no such
//!    path (the Arch recipes do that, as `$srcdir` must not be in a package);
//!    elsewhere the path does not exist on the user's machine.
//!
//! Without catalogs the interface is English.

#![allow(clippy::must_use_candidate, clippy::doc_markdown)]

use std::path::{Path, PathBuf};

pub use lcmd_core::i18n::{Fill, gettext, ngettext, npgettext, pgettext};

/// Name of the gettext text domain (and of the catalog files).
pub const DOMAIN: &str = "lcmd";

/// The value of `interface.language` that follows the system language.
pub const SYSTEM: &str = lcmd_core::InterfaceConfig::SYSTEM_LANGUAGE;

/// Environment variable naming the locale directory (overrides the lookup
/// relative to the executable).
pub const LOCALE_DIR_ENV: &str = "LCMD_LOCALE_DIR";

/// Directory with the compiled catalogs, if there is one.
pub fn locale_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(LOCALE_DIR_ENV).filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let installed = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share").join("locale")))
        .filter(|dir| !available_languages_in(dir).iter().all(|l| l.code == "en"));
    installed.or_else(|| {
        option_env!("LCMD_BUILD_LOCALE")
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
    })
}

/// Sets up translation: honours the configured language (`system` or a code
/// from [`available_languages`]), registers the catalogs and the lookups. Call
/// once, at the start of the program, before GTK is initialised. Without
/// catalogs everything stays English.
///
/// Returns `Some(exit_code)` when the program was started again with another
/// environment (Windows only: the caller must exit with that code); on Unix the
/// process image is replaced and the call does not return in that case.
pub fn init(configured_language: &str) -> Option<i32> {
    init_with(locale_dir().as_deref(), configured_language)
}

/// [`init`] with an explicit locale directory.
///
/// gettext chooses the language from environment variables, and changing the
/// environment of a running process is `unsafe` (and `unsafe` is forbidden in
/// this workspace). So when the configured language needs a different
/// environment than the process has, the program starts itself again with the
/// right one, once, before anything else has happened.
pub fn init_with(locale_dir: Option<&Path>, configured_language: &str) -> Option<i32> {
    let language = effective_language(locale_dir, configured_language);
    if let Some(language) = &language {
        let wanted = wanted_environment(language);
        if std::env::var_os(RELAUNCHED_ENV).is_none() {
            if let Some(warning) = &wanted.warning {
                eprintln!("{warning}");
            }
            if !wanted.changes.is_empty() {
                return relaunch(&wanted.changes);
            }
        }
    }
    if let Some(dir) = locale_dir {
        let _ = gettextrs::bindtextdomain(DOMAIN, dir);
    }
    let _ = gettextrs::bind_textdomain_codeset(DOMAIN, "UTF-8");
    let _ = gettextrs::textdomain(DOMAIN);
    lcmd_core::i18n::set_translator(lcmd_core::i18n::Translator {
        gettext: |msgid| gettextrs::dgettext(DOMAIN, msgid),
        pgettext: |context, msgid| gettextrs::pgettext(context, msgid),
        ngettext: |one, other, n| gettextrs::dngettext(DOMAIN, one, other, n),
        npgettext: |context, one, other, n| gettextrs::npgettext(context, one, other, n),
    });
    lcmd_core::i18n::set_language(&interface_language(language.as_deref()));
    None
}

/// The language the interface is shown in: the configured one, else the
/// first of the system's languages as GLib reads them (`LANGUAGE`, the locale
/// variables; the user's locale on Windows), `C` when there is none.
fn interface_language(configured: Option<&str>) -> String {
    configured.map_or_else(
        || {
            glib::language_names()
                .iter()
                .map(glib::GString::as_str)
                .find(|name| !name.is_empty())
                .unwrap_or("C")
                .to_owned()
        },
        str::to_owned,
    )
}

/// Set in the environment of the restarted program, so that it never restarts
/// again.
const RELAUNCHED_ENV: &str = "LCMD_LANGUAGE_APPLIED";

/// A change of the relaunch environment: `Some(value)` sets the variable,
/// `None` removes it.
type EnvChange = (&'static str, Option<String>);

/// What the restarted program needs so that gettext uses `language`, and a
/// warning for the user when that is not possible.
#[derive(Debug, Default, PartialEq, Eq)]
struct WantedEnvironment {
    changes: Vec<EnvChange>,
    warning: Option<String>,
}

/// The environment variables that differ from what the process has and that
/// make gettext use `language`.
///
/// GNU gettext reads `LANGUAGE` before the locale variables, but ignores it
/// when the message locale is plain `C`/`POSIX` (glibc treats `C.UTF-8` so
/// too): a process without a real locale (containers, minimal installs, some
/// launchers) would stay English whatever the configuration says. So on Unix,
/// for a language other than English, a C message locale is replaced with an
/// installed real one (see [`locale_changes`]); `LANGUAGE` still selects the
/// catalog. Windows has no POSIX locales, `LANGUAGE` alone is enough there.
fn wanted_environment(language: &str) -> WantedEnvironment {
    let get = |name: &str| std::env::var(name).ok();
    let mut wanted = WantedEnvironment::default();
    if get("LANGUAGE").as_deref() != Some(language) {
        wanted.changes.push(("LANGUAGE", Some(language.to_owned())));
    }
    #[cfg(unix)]
    {
        let fix = locale_changes(language, &get, &installed_locales);
        wanted.changes.extend(fix.changes);
        wanted.warning = fix.warning;
    }
    wanted
}

#[cfg(unix)]
/// Whether a locale name is the `C`/`POSIX` locale in any spelling
/// (`C.UTF-8`, `C.utf8`, `POSIX`, `C@modifier`); empty counts as `C`.
fn is_c_locale(name: &str) -> bool {
    let base = name.split(['.', '@']).next().unwrap_or("");
    base.is_empty() || base == "C" || base == "POSIX"
}

#[cfg(unix)]
/// The locale categories other than `LC_MESSAGES` (and `LC_ALL`), as variable
/// names.
const OTHER_CATEGORIES: &[&str] = &[
    "LC_CTYPE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
];

#[cfg(unix)]
/// The locale part of [`wanted_environment`]: pure, with the environment
/// (`env`) and the installed locales (`installed`, asked only when needed)
/// as parameters.
///
/// Nothing changes for English, or when the message locale (`LC_ALL`, else
/// `LC_MESSAGES`, else `LANG`; empty or unset is `C`) is a real one. Otherwise
/// only the message category is replaced, so numbers, dates and sorting of the
/// user stay as they are: `LC_MESSAGES` is set to an installed locale (see
/// [`pick_locale`]). A set `LC_ALL` would override it, so it is removed and
/// its value given to every other category instead. Without an installed
/// locale there is no change and a warning.
fn locale_changes(
    language: &str,
    env: &dyn Fn(&str) -> Option<String>,
    installed: &dyn Fn() -> Vec<String>,
) -> WantedEnvironment {
    let get = |name: &str| env(name).filter(|value| !value.is_empty());
    let lc_all = get("LC_ALL");
    let effective = lc_all
        .clone()
        .or_else(|| get("LC_MESSAGES"))
        .or_else(|| get("LANG"))
        .unwrap_or_default();
    if language == "en" || !is_c_locale(&effective) {
        return WantedEnvironment::default();
    }
    let Some(chosen) = pick_locale(language, &installed()) else {
        return WantedEnvironment {
            changes: Vec::new(),
            warning: Some(format!(
                "lcmd: the interface language \"{language}\" cannot be applied: the system locale is \
                 \"{}\" and no other locale is installed, so the translation stays \
                 unused (install a locale such as en_US.UTF-8)",
                if effective.is_empty() {
                    "C"
                } else {
                    &effective
                }
            )),
        };
    };
    let mut changes = Vec::new();
    if let Some(all) = lc_all {
        changes.push(("LC_ALL", None));
        changes.extend(
            OTHER_CATEGORIES
                .iter()
                .map(|name| (*name, Some(all.clone()))),
        );
    }
    changes.push(("LC_MESSAGES", Some(chosen)));
    WantedEnvironment {
        changes,
        warning: None,
    }
}

#[cfg(unix)]
/// The locale for messages out of the installed ones (names as `locale -a`
/// prints them): a UTF-8 locale of the language (`pl_PL.utf8` for `pl`,
/// `pt_BR.utf8` for `pt_BR`), else `en_US`, else any UTF-8 locale; never
/// `C`/`POSIX`. `LANGUAGE` selects the catalog, the locale only has to be real.
fn pick_locale(language: &str, installed: &[String]) -> Option<String> {
    let utf8 = |name: &&String| {
        let codeset = name
            .split_once('.')
            .map(|(_, rest)| rest.to_ascii_lowercase());
        let codeset = codeset
            .as_deref()
            .map(|rest| rest.split('@').next().unwrap_or(""));
        !is_c_locale(name) && matches!(codeset, Some("utf8" | "utf-8"))
    };
    let candidates = installed.iter().filter(utf8).collect::<Vec<_>>();
    let of_language = |prefix: &str| {
        candidates
            .iter()
            .find(|name| {
                name.strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(['_', '.', '@']))
            })
            .map(|name| (**name).clone())
    };
    of_language(language)
        .or_else(|| of_language(language.split('_').next().unwrap_or(language)))
        .or_else(|| of_language("en_US"))
        .or_else(|| candidates.first().map(|name| (**name).clone()))
}

/// The installed locales: `locale -a` (one short process, only run when the
/// system locale is `C`), else the directories of `/usr/lib/locale`. No way
/// to ask libc without `unsafe` (`setlocale` is an unsafe function in
/// `gettext-rs`), and probing a guessed name list would miss locales.
#[cfg(unix)]
fn installed_locales() -> Vec<String> {
    let listed = std::process::Command::new("locale")
        .arg("-a")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|names| !names.is_empty());
    listed.unwrap_or_else(|| {
        std::fs::read_dir("/usr/lib/locale")
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect()
    })
}

#[cfg(unix)]
fn relaunch(environment: &[EnvChange]) -> Option<i32> {
    use std::os::unix::process::CommandExt;
    let error = relaunch_command(environment)?.exec();
    eprintln!("lcmd: could not apply the interface language: {error}");
    None
}

#[cfg(not(unix))]
fn relaunch(environment: &[EnvChange]) -> Option<i32> {
    match relaunch_command(environment)?.status() {
        Ok(status) => Some(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("lcmd: could not apply the interface language: {error}");
            None
        }
    }
}

fn relaunch_command(environment: &[EnvChange]) -> Option<std::process::Command> {
    let exe = std::env::current_exe().ok()?;
    let mut command = std::process::Command::new(exe);
    command.args(std::env::args_os().skip(1));
    command.env(RELAUNCHED_ENV, "1");
    for (name, value) in environment {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    Some(command)
}

/// The value for `LANGUAGE` that follows from the configuration, or `None` to
/// leave the language to the environment. `en` is always valid (the source
/// language); other codes need a catalog.
fn effective_language(locale_dir: Option<&Path>, configured: &str) -> Option<String> {
    let configured = configured.trim();
    if configured.is_empty() || configured == SYSTEM {
        return None;
    }
    if configured == "en" {
        return Some("en".to_owned());
    }
    let known = locale_dir.is_some_and(|dir| {
        available_languages_in(dir)
            .iter()
            .any(|language| language.code == configured)
    });
    known.then(|| configured.to_owned())
}

/// A language the interface can be shown in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Language {
    /// The locale code used for the catalog directory and `interface.language`.
    pub code: String,
    /// The language's own name for itself ("Polski").
    pub name: String,
}

/// English plus the languages with a compiled catalog, sorted by code.
pub fn available_languages() -> Vec<Language> {
    locale_dir().map_or_else(
        || available_languages_in(Path::new("")),
        |dir| available_languages_in(&dir),
    )
}

/// [`available_languages`] for a given locale directory.
pub fn available_languages_in(dir: &Path) -> Vec<Language> {
    let mut languages = vec![Language {
        code: "en".to_owned(),
        name: native_name("en"),
    }];
    let mut found = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .join("LC_MESSAGES")
                .join(format!("{DOMAIN}.mo"))
                .is_file()
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|code| code != "en")
        .collect::<Vec<_>>();
    found.sort();
    languages.extend(found.into_iter().map(|code| Language {
        name: native_name(&code),
        code,
    }));
    languages
}

/// The name of a language in that language. Languages are never translated
/// (a user who cannot read the current language must still find theirs); a
/// code without an entry here is shown as it is.
pub fn native_name(code: &str) -> String {
    const NAMES: &[(&str, &str)] = &[
        ("ar", "العربية"),
        ("bg", "Български"),
        ("ca", "Català"),
        ("cs", "Čeština"),
        ("da", "Dansk"),
        ("de", "Deutsch"),
        ("el", "Ελληνικά"),
        ("en", "English"),
        ("es", "Español"),
        ("et", "Eesti"),
        ("fi", "Suomi"),
        ("fr", "Français"),
        ("he", "עברית"),
        ("hr", "Hrvatski"),
        ("hu", "Magyar"),
        ("id", "Bahasa Indonesia"),
        ("it", "Italiano"),
        ("ja", "日本語"),
        ("ko", "한국어"),
        ("lt", "Lietuvių"),
        ("lv", "Latviešu"),
        ("nb", "Norsk bokmål"),
        ("nl", "Nederlands"),
        ("pl", "Polski"),
        ("pt", "Português"),
        ("pt_BR", "Português (Brasil)"),
        ("ro", "Română"),
        ("ru", "Русский"),
        ("sk", "Slovenčina"),
        ("sl", "Slovenščina"),
        ("sr", "Српски"),
        ("sv", "Svenska"),
        ("tr", "Türkçe"),
        ("uk", "Українська"),
        ("vi", "Tiếng Việt"),
        ("zh_CN", "中文 (简体)"),
        ("zh_TW", "中文 (繁體)"),
    ];
    NAMES
        .iter()
        .find(|(candidate, _)| *candidate == code)
        .map_or_else(|| code.to_owned(), |(_, name)| (*name).to_owned())
}

/// The choices of the language setting: `(value, label)`, "System default"
/// first. The label of the first one is translated, the others are not.
pub fn language_choices() -> Vec<(String, String)> {
    std::iter::once((SYSTEM.to_owned(), gettext("System default")))
        .chain(
            available_languages()
                .into_iter()
                .map(|language| (language.code, language.name)),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locale_with(codes: &[&str]) -> tempfile_dir::Dir {
        let dir = tempfile_dir::Dir::new();
        for code in codes {
            let catalog = dir.path().join(code).join("LC_MESSAGES");
            std::fs::create_dir_all(&catalog).unwrap();
            std::fs::write(catalog.join("lcmd.mo"), b"").unwrap();
        }
        dir
    }

    /// A throwaway directory without an extra dependency.
    mod tempfile_dir {
        use std::path::{Path, PathBuf};

        pub struct Dir(PathBuf);

        impl Dir {
            pub fn new() -> Self {
                let path = std::env::temp_dir().join(format!(
                    "lcmd-i18n-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_nanos())
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn languages_are_english_plus_directories_with_a_catalog() {
        let dir = locale_with(&["pl", "cs", "sk"]);
        std::fs::create_dir_all(dir.path().join("fr")).unwrap();
        let codes = available_languages_in(dir.path())
            .into_iter()
            .map(|language| language.code)
            .collect::<Vec<_>>();
        assert_eq!(codes, ["en", "cs", "pl", "sk"]);
        let names = available_languages_in(dir.path())
            .into_iter()
            .map(|language| language.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["English", "Čeština", "Polski", "Slovenčina"]);
    }

    /// The build compiles the catalogs of `po/LINGUAS` itself, so a build from
    /// the repository offers every translation without `cargo xtask i18n
    /// compile` and without `LCMD_LOCALE_DIR`.
    #[test]
    fn the_build_provides_the_repository_catalogs() {
        let built = Path::new(concat!(env!("OUT_DIR"), "/locale"));
        let languages = available_languages_in(built);
        let pairs = languages
            .iter()
            .map(|l| (l.code.as_str(), l.name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            pairs,
            [
                ("en", "English"),
                ("cs", "Čeština"),
                ("da", "Dansk"),
                ("de", "Deutsch"),
                ("el", "Ελληνικά"),
                ("es", "Español"),
                ("et", "Eesti"),
                ("fi", "Suomi"),
                ("fr", "Français"),
                ("hu", "Magyar"),
                ("it", "Italiano"),
                ("lt", "Lietuvių"),
                ("lv", "Latviešu"),
                ("nb", "Norsk bokmål"),
                ("pl", "Polski"),
                ("pt", "Português"),
                ("ro", "Română"),
                ("sk", "Slovenčina"),
                ("sv", "Svenska"),
            ]
        );
        if std::env::var_os(LOCALE_DIR_ENV).is_none()
            && !std::env::current_exe().is_ok_and(|exe| {
                exe.parent()
                    .and_then(Path::parent)
                    .is_some_and(|prefix| prefix.join("share/locale").is_dir())
            })
        {
            assert_eq!(locale_dir().as_deref(), Some(built));
        }
    }

    #[test]
    fn without_a_locale_directory_only_english_is_available() {
        let missing = Path::new("/nonexistent/lcmd/locale");
        assert_eq!(available_languages_in(missing).len(), 1);
    }

    #[test]
    fn unknown_codes_fall_back_to_the_system_language() {
        let dir = locale_with(&["pl"]);
        let languages = Some(dir.path());
        assert_eq!(effective_language(languages, "system"), None);
        assert_eq!(effective_language(languages, ""), None);
        assert_eq!(effective_language(languages, "xx"), None);
        assert_eq!(effective_language(None, "pl"), None);
        assert_eq!(effective_language(languages, "pl").as_deref(), Some("pl"));
        assert_eq!(effective_language(None, "en").as_deref(), Some("en"));
    }

    #[test]
    fn language_codes_without_a_name_are_shown_as_they_are() {
        assert_eq!(native_name("pl"), "Polski");
        assert_eq!(native_name("zz"), "zz");
    }

    #[cfg(unix)]
    fn changes(
        language: &str,
        env: &[(&str, &str)],
        installed: &[&str],
    ) -> (Vec<(String, Option<String>)>, bool) {
        let fix = locale_changes(
            language,
            &|name| {
                env.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            },
            &|| installed.iter().map(|name| (*name).to_owned()).collect(),
        );
        let changes = fix
            .changes
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect();
        (changes, fix.warning.is_some())
    }

    #[cfg(unix)]
    fn set(name: &str, value: &str) -> (String, Option<String>) {
        (name.to_owned(), Some(value.to_owned()))
    }

    #[cfg(unix)]
    const INSTALLED: &[&str] = &["C", "C.utf8", "POSIX", "de_DE.utf8", "en_US.utf8"];

    #[cfg(unix)]
    #[test]
    fn c_locales_are_recognised_in_every_spelling() {
        for name in ["", "C", "POSIX", "C.UTF-8", "C.utf8", "C@x", "POSIX.UTF-8"] {
            assert!(is_c_locale(name), "{name}");
        }
        for name in ["en_US.UTF-8", "pl_PL", "Cs_CZ.UTF-8", "de_DE@euro"] {
            assert!(!is_c_locale(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_c_message_locale_is_replaced_for_a_translation() {
        // (environment, language, installed, expected changes)
        #[allow(clippy::type_complexity)]
        let table: &[(&[(&str, &str)], &str, &[&str], &[(&str, Option<&str>)])] = &[
            (
                &[("LANG", "C.UTF-8")],
                "pl",
                INSTALLED,
                &[("LC_MESSAGES", Some("en_US.utf8"))],
            ),
            (&[], "pl", INSTALLED, &[("LC_MESSAGES", Some("en_US.utf8"))]),
            (
                &[("LANG", "")],
                "pl",
                INSTALLED,
                &[("LC_MESSAGES", Some("en_US.utf8"))],
            ),
            (
                &[("LANG", "POSIX")],
                "de",
                INSTALLED,
                &[("LC_MESSAGES", Some("de_DE.utf8"))],
            ),
            (
                &[("LANG", "de_DE.UTF-8"), ("LC_MESSAGES", "POSIX")],
                "pl",
                &["pl_PL.utf8", "en_US.utf8"],
                &[("LC_MESSAGES", Some("pl_PL.utf8"))],
            ),
            (
                &[("LANG", "en_US.UTF-8"), ("LC_ALL", "")],
                "pl",
                INSTALLED,
                &[],
            ),
            // Only a C locale is installed besides non-UTF-8 ones.
            (&[("LANG", "C")], "pl", &["C", "pl_PL.iso88592"], &[]),
        ];
        for (env, language, installed, expected) in table {
            let (got, warning) = changes(language, env, installed);
            let expected = expected
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
                .collect::<Vec<_>>();
            assert_eq!(got, expected, "{env:?} for {language}");
            assert_eq!(warning, expected.is_empty() && is_c_env(env), "{env:?}");
        }
    }

    #[cfg(unix)]
    fn is_c_env(env: &[(&str, &str)]) -> bool {
        env.iter()
            .find(|(name, _)| *name == "LANG")
            .is_none_or(|(_, value)| is_c_locale(value))
    }

    #[cfg(unix)]
    #[test]
    fn lc_all_set_to_c_is_moved_to_the_other_categories() {
        let (got, warning) = changes(
            "pl",
            &[
                ("LC_ALL", "C"),
                ("LANG", "de_DE.UTF-8"),
                ("LC_TIME", "fr_FR"),
            ],
            INSTALLED,
        );
        assert!(!warning);
        assert_eq!(got[0], ("LC_ALL".to_owned(), None));
        assert_eq!(got.last().unwrap(), &set("LC_MESSAGES", "en_US.utf8"));
        for name in OTHER_CATEGORIES {
            assert!(got.contains(&set(name, "C")), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_locales_english_and_no_locale() {
        // A real message locale: nothing to do.
        assert_eq!(
            changes("pl", &[("LANG", "de_DE.UTF-8")], INSTALLED),
            (vec![], false)
        );
        assert_eq!(
            changes(
                "pl",
                &[("LC_ALL", "de_DE.UTF-8"), ("LC_MESSAGES", "C")],
                INSTALLED
            ),
            (vec![], false)
        );
        // English needs nothing, even in C.
        assert_eq!(
            changes("en", &[("LANG", "C.UTF-8")], INSTALLED),
            (vec![], false)
        );
        // No real locale at all: no change, one warning.
        assert_eq!(
            changes("pl", &[("LANG", "C.UTF-8")], &["C", "C.utf8", "POSIX"]),
            (vec![], true)
        );
        assert_eq!(changes("pl", &[("LC_ALL", "C")], &[]), (vec![], true));
    }

    #[cfg(unix)]
    #[test]
    fn the_message_locale_is_picked_by_language_then_english_then_any() {
        let list = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let pick = |language: &str, names: &[&str]| pick_locale(language, &list(names));
        assert_eq!(
            pick("pl", &["en_US.utf8", "pl_PL.utf8"]).as_deref(),
            Some("pl_PL.utf8")
        );
        assert_eq!(
            pick("pt_BR", &["pt_PT.utf8", "pt_BR.utf8"]).as_deref(),
            Some("pt_BR.utf8")
        );
        assert_eq!(
            pick("pt_BR", &["en_US.utf8", "pt_PT.utf8"]).as_deref(),
            Some("pt_PT.utf8")
        );
        assert_eq!(
            pick("pl", &["de_DE.utf8", "en_US.utf8"]).as_deref(),
            Some("en_US.utf8")
        );
        assert_eq!(pick("pl", &["de_DE.UTF-8"]).as_deref(), Some("de_DE.UTF-8"));
        assert_eq!(pick("pl", &["pl_PL", "C.utf8", "POSIX"]), None);
        assert_eq!(pick("pl", &[]), None);
    }
}
