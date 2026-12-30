use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::Serialize;
use thiserror::Error;

use super::files::{self, ConfigFile};
use super::migrate::{self, MigrationError};
use super::portable::{self, PathMap};
use super::schema::Config;
use crate::fileops::fault::{self, Point};
use crate::i18n::{Fill, gettext};

/// The single configuration file of versions before the split into
/// [`ConfigFile`]s; read once, then renamed to `lcmd.toml.bak`.
const LEGACY_FILE_NAME: &str = "lcmd.toml";

/// Lists of tables that are empty by default. An empty one is not written as
/// `name = []`, which would make a `[[name]]` block added by hand an error.
/// (An empty list whose default is not empty means "none" and is written.)
const OMITTED_WHEN_EMPTY: [&[&str]; 9] = [
    &["associations"],
    &["color_rules"],
    &["custom_columns"],
    &["user_commands"],
    &["rename", "presets"],
    &["rename", "scripts"],
    &["places", "bookmarks"],
    &["network", "locations"],
    &["plugins", "trusted"],
];

/// Values the program remembers by itself in a settings file. A change of one
/// of them alone does not rewrite a file that could not be read.
const REMEMBERED: [&str; 1] = ["command_palette_recent"];

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error(
        "{}",
        crate::i18n::gettext("could not resolve the configuration folder")
    )]
    NoConfigDirectory,
    #[error("{}", crate::i18n::gettext("invalid configuration path: {path}").fill(&[("path", .0)]))]
    InvalidPath(String),
    #[error("{}", crate::i18n::gettext("configuration I/O error: {error}").fill(&[("error", .0)]))]
    Io(#[from] io::Error),
    #[error("{}", crate::i18n::gettext("invalid TOML configuration: {error}").fill(&[("error", .0)]))]
    Parse(#[from] toml::de::Error),
    #[error("{}", crate::i18n::gettext("could not serialize configuration: {error}").fill(&[("error", .0)]))]
    Serialize(#[from] toml::ser::Error),
    #[error(transparent)]
    Migration(#[from] MigrationError),
}

/// The configuration, kept in memory as one [`Config`] and stored in the
/// files of [`ConfigFile`]: `settings.toml`, `desktop.toml`, `machine.toml`
/// and `secrets.toml` in the configuration folder, `state.toml` in the state
/// folder (the same folder when the configuration folder is overridden).
pub struct ConfigStore {
    dir: PathBuf,
    state_dir: PathBuf,
    config: Config,
    diagnostic: Option<String>,
    /// Portable mode: paths of the settings are kept as `${portable}…`.
    path_map: Option<PathMap>,
    /// The files that could not be read, each with what [`Self::save`] would
    /// have written right after loading. Such a file is written, after a copy
    /// of it is kept, only once its settings differ from that.
    unread: RefCell<BTreeMap<ConfigFile, toml::Table>>,
    /// Passwords of locations that are missing because `machine.toml` could
    /// not be read: they stay in `secrets.toml`.
    kept_secrets: toml::Table,
}

impl ConfigStore {
    /// Opens the configuration from the supplied directory, or from the resolved user config path.
    /// A caller-supplied path takes precedence over `LCMD_CONFIG_DIR`.
    pub fn open(config_dir: Option<&Path>) -> Result<Self, ConfigError> {
        let dir = resolve_config_dir(config_dir)?;
        let state_dir = resolve_state_dir(config_dir)?;
        // Portable mode (and no explicit folder): paths are stored relative.
        let path_map = if config_dir.is_none() {
            portable::path_map()
        } else {
            None
        };
        Self::open_mapped(dir, state_dir, path_map)
    }

    /// Whether nothing is left of an earlier use: no configuration file, no
    /// remembered state and no session. To be asked before anything opens the
    /// store, which writes the files of a new user.
    pub fn is_first_use(config_dir: Option<&Path>) -> bool {
        let (Ok(dir), Ok(state_dir), Ok(session)) = (
            resolve_config_dir(config_dir),
            resolve_state_dir(config_dir),
            crate::model::session::resolve_session_path(config_dir),
        ) else {
            return false;
        };
        nothing_stored(&dir, &state_dir, &session)
    }

    /// The configured interface language (`interface.language`) without opening
    /// the store: nothing is written, migrated or backed up, so it is safe to
    /// call before the real start-up. `None` when the file or the value is
    /// missing or unreadable.
    pub fn peek_language(config_dir: Option<&Path>) -> Option<String> {
        let directory = resolve_config_dir(config_dir).ok()?;
        [
            ConfigFile::Settings.file_name(),
            ConfigFile::Desktop.file_name(),
            ConfigFile::Machine.file_name(),
            LEGACY_FILE_NAME,
        ]
        .into_iter()
        .find_map(|name| {
            let table = fs::read_to_string(directory.join(name))
                .ok()?
                .parse::<toml::Table>()
                .ok()?;
            table
                .get("interface")?
                .get("language")?
                .as_str()
                .map(str::to_owned)
        })
    }

    /// Opens the configuration in `directory`, with the state file in the
    /// same folder.
    pub fn open_at(directory: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let directory = directory.into();
        Self::open_in(directory.clone(), directory)
    }

    /// Opens the configuration files in `dir` and the state file in `state_dir`.
    pub fn open_in(
        dir: impl Into<PathBuf>,
        state_dir: impl Into<PathBuf>,
    ) -> Result<Self, ConfigError> {
        Self::open_mapped(dir.into(), state_dir.into(), None)
    }

    fn open_mapped(
        dir: PathBuf,
        state_dir: PathBuf,
        path_map: Option<PathMap>,
    ) -> Result<Self, ConfigError> {
        let mut store = Self {
            dir,
            state_dir,
            config: Config::default(),
            diagnostic: None,
            path_map,
            unread: RefCell::default(),
            kept_secrets: toml::Table::new(),
        };
        let mut pending = Pending::default();
        let legacy = store.dir.join(LEGACY_FILE_NAME);
        let any_new_file = ConfigFile::ALL
            .into_iter()
            .any(|file| store.file_path(file).exists());
        if any_new_file {
            if legacy.exists() {
                eprintln!(
                    "lcmd: ignoring {} because the split configuration files exist",
                    legacy.display()
                );
            }
            pending = store.load_files();
        } else if legacy.exists() {
            store.migrate_legacy(&legacy)?;
        } else {
            store.seed_new_install();
        }
        if let Some(map) = &store.path_map {
            map.expand_config(&mut store.config);
        }
        if !pending.unread.is_empty() {
            let mut documents = store.documents()?;
            let unread = pending
                .unread
                .into_iter()
                .map(|file| (file, documents.remove(&file).unwrap_or_default()))
                .collect();
            store.unread = RefCell::new(unread);
        }
        if pending.migrated {
            store.save()?;
        } else if pending.moved {
            // Everything was read: files that cannot be written may stay so.
            let _ = store.save();
        }
        Ok(store)
    }

    /// Reads and merges the configuration files that exist. A file that
    /// cannot be read, whole or in part, is named in the diagnostic, copied
    /// and left as it is.
    fn load_files(&mut self) -> Pending {
        let mut tables = Vec::new();
        let mut problems = Vec::new();
        for file in ConfigFile::ALL {
            let contents = match fs::read(self.file_path(file)) {
                Ok(contents) => contents,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    problems.push((file, Problem::whole(None, error.to_string())));
                    continue;
                }
            };
            match parse_table(&contents) {
                Ok(table) => match Self::parse_document(files::merge(&[(file, table.clone())])) {
                    Ok(_) => tables.push((file, table)),
                    // A version this program does not know: none of it counts.
                    Err(ConfigError::Migration(error)) => {
                        problems.push((file, Problem::whole(None, error.to_string())));
                    }
                    Err(error) => {
                        problems.push((file, Problem::value(&contents, &error)));
                        tables.push((file, table));
                    }
                },
                Err(problem) => problems.push((file, problem)),
            }
        }
        let mut pending = Pending::default();
        let moved = tables
            .iter()
            .any(|(file, table)| files::has_moved(*file, table));
        if !tables.is_empty() {
            match Self::parse_document(files::merge(&tables)) {
                Ok((config, migrated)) => {
                    self.config = config;
                    pending.migrated = migrated;
                    pending.moved = moved;
                }
                Err(error) => {
                    // No file is at fault by itself: all of them are kept.
                    if problems.is_empty() {
                        problems.extend(
                            tables
                                .iter()
                                .map(|(file, _)| (*file, Problem::whole(None, error.to_string()))),
                        );
                    }
                    if let Some(config) = Self::readable_part(files::merge(&tables)) {
                        self.config = config;
                    }
                }
            }
        }
        // A state file alone holds no settings: that is still a new user.
        let has_settings = ConfigFile::ALL
            .into_iter()
            .any(|file| file != ConfigFile::State && self.file_path(file).exists());
        if has_settings && !says_show_hidden(&files::merge(&tables)) {
            self.config.general.show_hidden = true;
        }
        if problems
            .iter()
            .any(|(file, _)| *file == ConfigFile::Machine)
        {
            self.keep_secrets(&tables);
        }
        let messages: Vec<String> = problems
            .iter()
            .map(|(file, problem)| {
                let path = self.file_path(*file);
                let backup = keep_copy(&path).map_err(|error| error.to_string());
                problem.message(&path, backup)
            })
            .collect();
        if !messages.is_empty() {
            self.diagnostic = Some(messages.join("\n\n"));
        }
        pending.unread = problems.into_iter().map(|(file, _)| file).collect();
        pending
    }

    /// Remembers the passwords in `secrets.toml` that belong to no location
    /// that was read.
    fn keep_secrets(&mut self, tables: &[(ConfigFile, toml::Table)]) {
        let Some(secrets) = tables
            .iter()
            .find(|(file, _)| *file == ConfigFile::Secrets)
            .and_then(|(_, table)| table.get("locations"))
            .and_then(toml::Value::as_table)
        else {
            return;
        };
        let known = |name: &str| {
            let id = name.split('/').next().unwrap_or(name);
            self.config
                .network
                .locations
                .iter()
                .any(|location| location.id == id)
        };
        self.kept_secrets = secrets
            .iter()
            .filter(|(name, _)| !known(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
    }

    /// Splits the single file of older versions into the new files once and
    /// renames it to `lcmd.toml.bak` (never deleting it).
    fn migrate_legacy(&mut self, legacy: &Path) -> Result<(), ConfigError> {
        let contents = fs::read(legacy)?;
        // Whoever has this file has used lcmd, so hidden files stay shown
        // unless it says otherwise, also when it cannot be read.
        self.config.general.show_hidden = true;
        let parsed = parse_table(&contents).and_then(|mut document| {
            // The single file of older versions knew no plugins, and may
            // come from anywhere: it turns none on.
            document.remove(files::PLUGINS);
            let said = says_show_hidden(&document);
            Self::parse_document(document)
                .map(|(mut config, _)| {
                    config.general.show_hidden |= !said;
                    config
                })
                .map_err(|error| Problem::whole(None, error.to_string()))
        });
        match parsed {
            Ok(config) => {
                self.config = config;
                if let Err(error) = self.save() {
                    self.remove_files();
                    return Err(error);
                }
                move_aside(legacy)?;
            }
            Err(problem) => {
                let backup = move_aside(legacy).map_err(|error| error.to_string());
                self.diagnostic = Some(problem.message(legacy, backup));
            }
        }
        Ok(())
    }

    /// First run with this configuration folder: adds the sample rename scripts and
    /// writes the new files. This is the only place that adds them (they are not part of
    /// the defaults), so scripts the user deletes never come back and existing
    /// installations do not get them. When the files cannot be written nothing changes:
    /// the defaults stay and the next start counts as a new install again.
    fn seed_new_install(&mut self) {
        self.config.rename.scripts = crate::rename::sample_scripts();
        self.config.rename.presets = crate::rename::sample_presets();
        if self.save().is_err() {
            self.remove_files();
            self.config.rename.scripts.clear();
            self.config.rename.presets.clear();
        }
    }

    /// Takes away what the first save of these files wrote when it could not
    /// write all of them: the next start would take those that are there for
    /// the whole of the settings. Only to be called when none was there before.
    fn remove_files(&self) {
        for file in ConfigFile::ALL {
            let _ = fs::remove_file(self.file_path(file));
        }
    }

    /// The folder of `settings.toml`, `desktop.toml`, `machine.toml` and `secrets.toml`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where `file` is stored.
    pub fn file_path(&self, file: ConfigFile) -> PathBuf {
        match file {
            ConfigFile::State => self.state_dir.join(file.file_name()),
            _ => self.dir.join(file.file_name()),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    /// What could not be read and was replaced by defaults, if anything.
    pub fn diagnostic(&self) -> Option<&str> {
        self.diagnostic.as_deref()
    }

    pub fn get(&self, path: &str) -> Result<Option<toml::Value>, ConfigError> {
        let segments = path_segments(path)?;
        let mut value = toml::Value::try_from(&self.config)?;
        for segment in segments {
            let Some(table) = value.as_table() else {
                return Ok(None);
            };
            let Some(next) = table.get(segment) else {
                return Ok(None);
            };
            value = next.clone();
        }
        Ok(Some(value))
    }

    /// Sets a dotted TOML key and validates the complete updated configuration before applying it.
    pub fn set<T: Serialize>(&mut self, path: &str, value: T) -> Result<(), ConfigError> {
        let segments = path_segments(path)?;
        let value = toml::Value::try_from(value).map_err(ConfigError::Serialize)?;
        let mut document = toml::Value::try_from(&self.config)?;
        let mut parent = &mut document;
        for segment in &segments[..segments.len() - 1] {
            let table = parent
                .as_table_mut()
                .ok_or_else(|| ConfigError::InvalidPath(path.to_owned()))?;
            parent = table
                .entry((*segment).to_owned())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !parent.is_table() {
                return Err(ConfigError::InvalidPath(path.to_owned()));
            }
        }
        parent
            .as_table_mut()
            .ok_or_else(|| ConfigError::InvalidPath(path.to_owned()))?
            .insert(segments[segments.len() - 1].to_owned(), value);
        self.config = document.try_into().map_err(ConfigError::Parse)?;
        Ok(())
    }

    /// Writes every key to the file of its category; files whose content did
    /// not change are left alone. A file that could not be read is written
    /// only when one of its settings has changed, after a copy of it is kept.
    pub fn save(&self) -> Result<(), ConfigError> {
        let mut result = Ok(());
        for (file, table) in self.documents()? {
            let written = self.save_file(file, &table);
            result = result.and(written);
        }
        result
    }

    fn save_file(&self, file: ConfigFile, table: &toml::Table) -> Result<(), ConfigError> {
        let path = self.file_path(file);
        let unread = self
            .unread
            .borrow()
            .get(&file)
            .map(|loaded| settings_of(loaded) == settings_of(table));
        match unread {
            Some(true) => return Ok(()),
            // The text on disk may have changed since it was copied.
            Some(false) if path.exists() => {
                keep_copy(&path)?;
            }
            _ => {}
        }
        // Nobody has saved a password: no secrets file to create.
        if file == ConfigFile::Secrets && table.len() <= 1 && !path.exists() {
            return Ok(());
        }
        let contents = format!("{}\n{}", file.header(), toml::to_string_pretty(table)?);
        if !fs::read_to_string(&path).is_ok_and(|old| old == contents) {
            atomic_write(&path, contents.as_bytes())?;
        }
        self.unread.borrow_mut().remove(&file);
        Ok(())
    }

    /// The content of every file for the configuration as it is now.
    fn documents(&self) -> Result<BTreeMap<ConfigFile, toml::Table>, ConfigError> {
        let toml::Value::Table(document) = (match &self.path_map {
            Some(map) => {
                let mut config = self.config.clone();
                map.collapse_config(&mut config);
                toml::Value::try_from(&config)?
            }
            None => toml::Value::try_from(&self.config)?,
        }) else {
            return Err(ConfigError::Migration(MigrationError::InvalidRoot));
        };
        let mut documents = files::split(&document);
        for table in documents.values_mut() {
            for path in OMITTED_WHEN_EMPTY {
                remove_empty_list(table, path);
            }
        }
        if !self.kept_secrets.is_empty()
            && let Some(secrets) = documents
                .entry(ConfigFile::Secrets)
                .or_default()
                .entry("locations")
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
        {
            for (name, value) in &self.kept_secrets {
                secrets.entry(name.clone()).or_insert_with(|| value.clone());
            }
        }
        Ok(documents)
    }

    fn parse_document(document: toml::Table) -> Result<(Config, bool), ConfigError> {
        let mut document = toml::Value::Table(document);
        let old_version = document
            .get("version")
            .and_then(toml::Value::as_integer)
            .unwrap_or(1);
        migrate::migrate(&mut document)?;
        let config = document.try_into().map_err(ConfigError::Parse)?;
        Ok((
            config,
            old_version < i64::from(migrate::CURRENT_CONFIG_VERSION),
        ))
    }

    /// The configuration without the values that cannot be read (a typing
    /// mistake, or a value only a newer version knows), so that one of them
    /// does not reset all settings. `None` when the version is not supported.
    fn readable_part(document: toml::Table) -> Option<Config> {
        let mut document = toml::Value::Table(document);
        migrate::migrate(&mut document).ok()?;
        drop_unreadable(&mut document, &|value| value.try_into::<Config>().is_ok());
        document.try_into().ok()
    }
}

/// Whether none of the files lcmd writes is there.
fn nothing_stored(dir: &Path, state_dir: &Path, session: &Path) -> bool {
    ConfigFile::ALL
        .into_iter()
        .map(|file| match file {
            ConfigFile::State => state_dir.join(file.file_name()),
            _ => dir.join(file.file_name()),
        })
        .chain([dir.join(LEGACY_FILE_NAME), session.to_owned()])
        // A file that cannot be looked at may well be one.
        .all(|path| matches!(path.try_exists(), Ok(false)))
}

/// Whether `document` says if hidden files are shown. They are off by default,
/// but settings of earlier use without the key mean that they are on, as they
/// were by default when the settings were made.
fn says_show_hidden(document: &toml::Table) -> bool {
    document
        .get("general")
        .and_then(|general| general.get("show_hidden"))
        .is_some_and(toml::Value::is_bool)
}

/// What [`ConfigStore::load_files`] leaves to be done once the paths of
/// portable mode are resolved.
#[derive(Default)]
struct Pending {
    unread: Vec<ConfigFile>,
    migrated: bool,
    /// An older version put sections into another file ([`files::has_moved`]).
    moved: bool,
}

/// Why a file cannot be read.
struct Problem {
    line: Option<usize>,
    reason: String,
    /// Only one value is at fault; the rest of the file counts.
    one_value: bool,
}

impl Problem {
    fn whole(line: Option<usize>, reason: String) -> Self {
        Self {
            line,
            reason,
            one_value: false,
        }
    }

    /// A value of `contents` that the configuration does not take.
    fn value(contents: &[u8], error: &ConfigError) -> Self {
        let text = String::from_utf8_lossy(contents);
        // Read again from the text, which knows where each value is.
        let (line, reason) = match toml::from_str::<Config>(&text) {
            Err(found) => (
                found.span().map(|span| line_of(contents, span.start)),
                found.message().to_owned(),
            ),
            Ok(_) => (None, error.to_string()),
        };
        Self {
            line,
            reason,
            one_value: true,
        }
    }

    /// The message about the file `path`, whose copy is `backup`.
    fn message(&self, path: &Path, backup: Result<PathBuf, String>) -> String {
        let reason = self.reason.trim().trim_end_matches('.');
        let path = path.display();
        let what = match self.line {
            // Translators: a settings file that cannot be read. {path} is the
            // file, {line} the line number, {reason} what is wrong.
            Some(line) => gettext("{path}, line {line}: {reason}.").fill(&[
                ("path", &path),
                ("line", &line),
                ("reason", &reason),
            ]),
            // Translators: {path} is the settings file, {reason} what is wrong.
            None => gettext("{path}: {reason}.").fill(&[("path", &path), ("reason", &reason)]),
        };
        let defaults = if self.one_value {
            gettext("The default is used for what cannot be read until the file is fixed.")
        } else {
            gettext("Default settings are used until the file is fixed.")
        };
        let copy = match backup {
            // Translators: {path} is the copy of a settings file.
            Ok(path) => {
                gettext("A copy of the file is in {path}.").fill(&[("path", &path.display())])
            }
            // Translators: {error} is why the copy could not be made.
            Err(error) => gettext("No copy could be made: {error}.").fill(&[("error", &error)]),
        };
        format!("{what}\n{defaults}\n{copy}")
    }
}

/// The line, counted from 1, of the byte `at` of `contents`.
fn line_of(contents: &[u8], at: usize) -> usize {
    let before = &contents[..at.min(contents.len())];
    before.split(|byte| *byte == b'\n').count()
}

fn parse_table(contents: &[u8]) -> Result<toml::Table, Problem> {
    let text = std::str::from_utf8(contents).map_err(|error| {
        Problem::whole(
            Some(line_of(contents, error.valid_up_to())),
            gettext("the text is not valid UTF-8"),
        )
    })?;
    toml::from_str(text).map_err(|error: toml::de::Error| {
        Problem::whole(
            error.span().map(|span| line_of(contents, span.start)),
            error.message().to_owned(),
        )
    })
}

/// A file's table without what does not make it a changed file.
fn settings_of(table: &toml::Table) -> toml::Table {
    let mut table = table.clone();
    for key in REMEMBERED {
        table.remove(key);
    }
    table
}

fn remove_empty_list(table: &mut toml::Table, path: &[&str]) {
    match path {
        [key] => {
            if table
                .get(*key)
                .and_then(toml::Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                table.remove(*key);
            }
        }
        [key, rest @ ..] => {
            if let Some(inner) = table.get_mut(*key).and_then(toml::Value::as_table_mut) {
                remove_empty_list(inner, rest);
            }
        }
        [] => {}
    }
}

/// Takes the values out of `value` that `reads` refuses, and returns whether
/// the rest can be read. An item of a list (a rule, a user command) stays or
/// goes as a whole: without one of its values it could do something else than
/// the user wrote.
fn drop_unreadable(value: &mut toml::Value, reads: &dyn Fn(toml::Value) -> bool) -> bool {
    if reads(value.clone()) {
        return true;
    }
    match value {
        toml::Value::Table(table) => {
            for (key, mut item) in std::mem::take(table) {
                let readable = drop_unreadable(&mut item, &|item| {
                    reads(toml::Value::Table(toml::Table::from_iter([(
                        key.clone(),
                        item,
                    )])))
                });
                if readable {
                    table.insert(key, item);
                }
            }
        }
        toml::Value::Array(items) => {
            items.retain(|item| reads(toml::Value::Array(vec![item.clone()])));
        }
        _ => return false,
    }
    reads(value.clone())
}

/// Renames `path` to `<path>.bak`, or `.bak.1`, `.bak.2`, ... when that is
/// taken: a backup is never overwritten or deleted.
fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let target = backup_names(path)
        .find(|target| !target.exists())
        .ok_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists))?;
    fs::rename(path, &target)?;
    Ok(target)
}

/// Copies `path` to the next free backup name and returns it; a backup that
/// already holds the same content is returned instead of another copy.
pub(crate) fn keep_copy(path: &Path) -> io::Result<PathBuf> {
    let contents = fs::read(path)?;
    for target in backup_names(path) {
        if !target.exists() {
            // Complete or not at all: half a copy would pass for one.
            atomic_write(&target, &contents)?;
            return Ok(target);
        }
        if fs::read(&target).is_ok_and(|old| old == contents) {
            return Ok(target);
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// `<path>.bak`, `<path>.bak.1`, `<path>.bak.2`, ...
fn backup_names(path: &Path) -> impl Iterator<Item = PathBuf> {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    let first = PathBuf::from(&name);
    std::iter::once(first).chain((1..=u32::MAX).map(move |number| {
        let mut numbered = name.clone();
        numbered.push(format!(".{number}"));
        PathBuf::from(numbered)
    }))
}

/// Resolves an explicit directory first, then `LCMD_CONFIG_DIR`, then the portable
/// data folder (see [`portable`]), then the platform config path.
pub fn resolve_config_dir(override_dir: Option<&Path>) -> Result<PathBuf, ConfigError> {
    if let Some(path) = override_dir {
        return Ok(path.to_path_buf());
    }
    if let Some(path) = std::env::var_os("LCMD_CONFIG_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if let Some(path) = portable::data_dir() {
        return Ok(path);
    }
    ProjectDirs::from("io.github", "mrgryzon", "lcmd")
        .map(|directories| directories.config_dir().to_path_buf())
        .ok_or(ConfigError::NoConfigDirectory)
}

/// The folder of `state.toml`: the override (or `LCMD_CONFIG_DIR`) itself, like the
/// session file, otherwise the platform state folder (`$XDG_STATE_HOME/lcmd`; the
/// configuration folder where the platform has none, such as Windows).
pub fn resolve_state_dir(override_dir: Option<&Path>) -> Result<PathBuf, ConfigError> {
    if let Some(path) = override_dir {
        return Ok(path.to_path_buf());
    }
    if let Some(path) = std::env::var_os("LCMD_CONFIG_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if let Some(path) = portable::data_dir() {
        return Ok(path);
    }
    ProjectDirs::from("io.github", "mrgryzon", "lcmd")
        .map(|directories| {
            directories
                .state_dir()
                .unwrap_or_else(|| directories.config_dir())
                .to_path_buf()
        })
        .ok_or(ConfigError::NoConfigDirectory)
}

fn path_segments(path: &str) -> Result<Vec<&str>, ConfigError> {
    let segments: Vec<_> = path.split('.').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        return Err(ConfigError::InvalidPath(path.to_owned()));
    }
    Ok(segments)
}

pub(crate) fn atomic_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    atomic_write_with(path, |file| file.write_all(contents))
}

fn atomic_write_with(
    path: &Path,
    write_contents: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    // A link, as dotfile managers make them, stays: the file it leads to is
    // written. One that leads nowhere is replaced.
    let target = fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_symlink())
        .then(|| fs::canonicalize(path).ok())
        .flatten();
    let target = target.as_deref().unwrap_or(path);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    // The name says what is left when the process ends before the rename.
    let mut prefix = OsString::from(".");
    prefix.push(target.file_name().unwrap_or_default());
    prefix.push(".lcmd-save-");
    fault::hit(Point::Create, path)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(&prefix)
        .tempfile_in(parent)?;
    fault::hit(Point::Write, path)?;
    write_contents(temporary.as_file_mut())?;
    fault::hit(Point::Sync, path)?;
    temporary.as_file().sync_all()?;
    fault::hit(Point::Rename, path)?;
    temporary.persist(target).map_err(|error| error.error)?;
    if let Ok(directory) = fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rename::sample_scripts;

    const CONFIG_FILE_NAME: &str = LEGACY_FILE_NAME;

    /// A folder with an old single-file configuration and the store opened on it.
    fn open_legacy(contents: &str) -> (tempfile::TempDir, ConfigStore) {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(CONFIG_FILE_NAME), contents).unwrap();
        let store = ConfigStore::open_at(directory.path()).unwrap();
        (directory, store)
    }

    fn read(directory: &Path, file: ConfigFile) -> String {
        fs::read_to_string(directory.join(file.file_name())).unwrap_or_default()
    }

    #[test]
    fn only_a_folder_without_any_trace_is_a_first_use() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path();
        assert!(ConfigStore::is_first_use(Some(config)));
        assert!(ConfigStore::is_first_use(Some(&config.join("not-there"))));
        let traces = ConfigFile::ALL
            .into_iter()
            .map(ConfigFile::file_name)
            .chain([LEGACY_FILE_NAME, "session.toml"]);
        for name in traces {
            fs::write(config.join(name), "").unwrap();
            assert!(!ConfigStore::is_first_use(Some(config)), "{name}");
            fs::remove_file(config.join(name)).unwrap();
        }
        // Opening the store writes the files of a new user: ask before.
        ConfigStore::open(Some(config)).unwrap();
        assert!(!ConfigStore::is_first_use(Some(config)));
    }

    #[test]
    fn portable_mode_stores_paths_relative_and_resolves_the_folders() {
        use super::super::portable::{Mode, TEST_LOCK, set_for_tests};
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let program = tempfile::tempdir().unwrap();
        let data = program.path().join("lcmd-data");
        fs::create_dir(&data).unwrap();
        set_for_tests(
            Mode::On {
                program_dir: program.path().to_path_buf(),
                data_dir: data.clone(),
            },
            false,
        );
        // The order: option, variable (not set here), marker.
        let explicit = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_config_dir(Some(explicit.path())).unwrap(),
            explicit.path()
        );
        let variable_given = std::env::var_os("LCMD_CONFIG_DIR").is_some();
        if !variable_given {
            assert_eq!(resolve_config_dir(None).unwrap(), data);
            assert_eq!(resolve_state_dir(None).unwrap(), data);
        }
        let editor = program.path().join("tools").join("ed");
        let mut store = ConfigStore::open_mapped(
            data.clone(),
            data.clone(),
            super::super::portable::path_map(),
        )
        .unwrap();
        store.config_mut().general.editor_cmd = editor.display().to_string();
        store
            .config_mut()
            .places
            .bookmarks
            .push(crate::BookmarkConfig {
                location: "/elsewhere".to_owned(),
                label: String::new(),
            });
        store.save().unwrap();
        let on_disk = format!(
            "{}{}",
            read(&data, ConfigFile::Desktop),
            read(&data, ConfigFile::Machine)
        );
        assert!(on_disk.contains("${portable}"), "{on_disk}");
        assert!(
            !on_disk.contains(&program.path().display().to_string()),
            "{on_disk}"
        );
        // Another place for the same copy: the stored text follows it.
        let reopened =
            ConfigStore::open_mapped(data.clone(), data, super::super::portable::path_map())
                .unwrap();
        assert_eq!(
            reopened.config().general.editor_cmd,
            editor.display().to_string()
        );
        assert_eq!(reopened.config().places.bookmarks[0].location, "/elsewhere");
        set_for_tests(Mode::Off, false);
    }

    #[test]
    fn a_new_install_gets_the_sample_scripts_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let store = ConfigStore::open_at(&path).unwrap();
        assert_eq!(store.config().rename.scripts, sample_scripts());
        assert!(
            path.join("settings.toml").exists(),
            "the new file is written"
        );
        let reopened = ConfigStore::open_at(&path).unwrap();
        assert_eq!(reopened.config().rename.scripts, sample_scripts());
    }

    /// Hidden files are off for a new user; settings from before that default
    /// keep showing them.
    #[test]
    fn hidden_files_are_off_only_for_new_users() {
        let shown = |store: &ConfigStore| store.config().general.show_hidden;
        let new = tempfile::tempdir().unwrap();
        assert!(!shown(&ConfigStore::open_at(new.path()).unwrap()));
        assert!(!shown(&ConfigStore::open_at(new.path()).unwrap()));
        // What the program remembers is not a setting.
        let state_only = tempfile::tempdir().unwrap();
        let state = state_only.path().join(ConfigFile::State.file_name());
        fs::write(state, "version = 7\n").unwrap();
        assert!(!shown(&ConfigStore::open_at(state_only.path()).unwrap()));

        for (key, expected) in [
            ("show_hidden = true\n", true),
            ("show_hidden = false\n", false),
            ("", true),
            // A value that cannot be read, as if it were not there.
            ("show_hidden = \"yes\"\n", true),
        ] {
            let text = format!("version = 7\n[general]\n{key}");
            for name in [ConfigFile::Settings.file_name(), LEGACY_FILE_NAME] {
                if name == LEGACY_FILE_NAME && key.contains("yes") {
                    continue;
                }
                let directory = tempfile::tempdir().unwrap();
                let file = directory.path().join(name);
                fs::write(&file, &text).unwrap();
                let store = ConfigStore::open_at(directory.path()).unwrap();
                assert_eq!(shown(&store), expected, "{name}: {key:?}");
                if name == LEGACY_FILE_NAME {
                    assert_eq!(
                        shown(&ConfigStore::open_at(directory.path()).unwrap()),
                        expected
                    );
                } else {
                    // Nothing is written at start for this.
                    assert_eq!(fs::read_to_string(&file).unwrap(), text);
                }
            }
        }

        // Another file alone, and files that cannot be read: not a new user.
        for (name, text) in [
            (ConfigFile::Machine.file_name(), "version = 7\n"),
            (ConfigFile::Settings.file_name(), "[general\n"),
            (ConfigFile::Settings.file_name(), "version = 999\n"),
            (LEGACY_FILE_NAME, "[general\n"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            fs::write(directory.path().join(name), text).unwrap();
            let store = ConfigStore::open_at(directory.path()).unwrap();
            assert!(shown(&store), "{name}: {text:?}");
            if name == ConfigFile::Settings.file_name() {
                store.save().unwrap();
                let file = directory.path().join(name);
                assert_eq!(fs::read_to_string(file).unwrap(), text, "left alone");
            }
        }
    }

    #[test]
    fn deleted_samples_stay_deleted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        store.config_mut().rename.scripts.clear();
        store.save().unwrap();
        assert!(matches!(
            ConfigStore::open_at(&path)
                .unwrap()
                .config()
                .rename
                .scripts
                .as_slice(),
            []
        ));
    }

    #[test]
    fn an_existing_file_never_gets_samples() {
        let (_directory, store) = open_legacy("version = 1\n");
        assert!(matches!(store.config().rename.scripts.as_slice(), []));
        assert!(matches!(
            crate::Config::default().rename.scripts.as_slice(),
            []
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_first_save_seeds_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let locked = directory.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        // The configuration folder cannot be created inside the read-only one.
        let store = ConfigStore::open_at(locked.join("config")).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(store.config().rename.scripts.as_slice(), []));
        assert!(!locked.join("config").exists());
    }

    #[test]
    fn layout_and_visibility_settings_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        store.set("layout.orientation", "vertical").unwrap();
        store.set("layout.panel_ratio", 0.65).unwrap();
        store.set("layout.visible_panels", "right").unwrap();
        store.set("appearance.show_button_bar", false).unwrap();
        store.save().unwrap();
        let loaded = ConfigStore::open_at(path).unwrap();
        assert_eq!(loaded.config().layout.orientation, "vertical");
        assert_eq!(loaded.config().layout.panel_ratio, 0.65);
        assert_eq!(loaded.config().layout.visible_panels, "right");
        assert!(!loaded.config().appearance.show_button_bar);
    }

    #[test]
    fn auto_single_panel_settings_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let defaults = ConfigStore::open_at(&path).unwrap();
        assert!(!defaults.config().layout.auto_single_panel);
        assert_eq!(defaults.config().layout.auto_single_panel_width, 1000);
        let mut store = defaults;
        store.set("layout.auto_single_panel", true).unwrap();
        store.set("layout.auto_single_panel_width", 1280).unwrap();
        store.save().unwrap();
        let loaded = ConfigStore::open_at(path).unwrap();
        assert!(loaded.config().layout.auto_single_panel);
        assert_eq!(loaded.config().layout.auto_single_panel_width, 1280);
        assert_eq!(loaded.config().layout.visible_panels, "both");
    }

    #[test]
    fn automount_removable_defaults_off_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        assert!(!store.config().general.automount_removable);
        store.set("general.automount_removable", true).unwrap();
        store.save().unwrap();
        let loaded = ConfigStore::open_at(path).unwrap();
        assert!(loaded.config().general.automount_removable);
    }

    #[test]
    fn input_and_diagnostics_settings_default_and_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        assert!(store.config().general.native_input);
        assert!(!store.config().general.diagnostic_log);
        store.set("general.native_input", false).unwrap();
        store.set("general.diagnostic_log", true).unwrap();
        store.save().unwrap();
        let loaded = ConfigStore::open_at(path.clone()).unwrap();
        assert!(!loaded.config().general.native_input);
        assert!(loaded.config().general.diagnostic_log);
        // Both belong to this computer.
        let machine = std::fs::read_to_string(path.join("machine.toml")).unwrap();
        assert!(machine.contains("native_input"), "{machine}");
        assert!(machine.contains("diagnostic_log"), "{machine}");
    }

    #[test]
    fn restore_all_windows_defaults_off_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        assert!(!store.config().general.restore_all_windows);
        store.set("general.restore_all_windows", true).unwrap();
        store.save().unwrap();
        let loaded = ConfigStore::open_at(path).unwrap();
        assert!(loaded.config().general.restore_all_windows);
    }

    #[test]
    fn legacy_single_panel_migrates_to_the_active_side() {
        let (_directory, store) = open_legacy("[layout]\nsingle_panel = true\n");
        let mut layout = store.config().layout.clone();
        assert!(layout.single_panel);
        assert!(layout.migrate_single_panel(crate::Side::Right));
        assert_eq!(layout.visible_panels, "right");
        assert!(!layout.single_panel);
        assert!(!layout.migrate_single_panel(crate::Side::Left));
        assert_eq!(layout.visible_panels, "right");
        let mut layout = crate::LayoutConfig {
            single_panel: true,
            ..crate::LayoutConfig::default()
        };
        layout.migrate_single_panel(crate::Side::Left);
        assert_eq!(layout.visible_panels, "left");
        let mut layout = crate::LayoutConfig {
            visible_panels: "bogus".into(),
            ..crate::LayoutConfig::default()
        };
        assert!(layout.migrate_single_panel(crate::Side::Left));
        assert_eq!(layout.visible_panels, "both");
        let text = toml::to_string(&layout).unwrap();
        // The legacy key is gone (`auto_single_panel` is a different key).
        assert!(!text.lines().any(|line| line.starts_with("single_panel")));
    }

    #[test]
    fn command_line_focus_setting_saves_and_reloads() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        assert_eq!(
            store.get("terminal.keep_command_line_focus").unwrap(),
            Some(toml::Value::Boolean(false))
        );
        store.set("terminal.keep_command_line_focus", true).unwrap();
        assert!(
            store
                .set("terminal.keep_command_line_focus", "yes")
                .is_err()
        );
        store.save().unwrap();
        let reopened = ConfigStore::open_at(&path).unwrap();
        assert!(reopened.config().terminal.keep_command_line_focus);
    }

    #[test]
    fn layout_density_saves_and_reloads() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        assert_eq!(store.config().appearance.layout_density, "skin");
        assert_eq!(
            store.get("appearance.layout_density").unwrap(),
            Some(toml::Value::String("skin".to_owned()))
        );
        store.set("appearance.layout_density", "compact").unwrap();
        assert!(store.set("appearance.layout_density", 1).is_err());
        store.save().unwrap();
        let reopened = ConfigStore::open_at(&path).unwrap();
        assert_eq!(reopened.config().appearance.layout_density, "compact");
    }

    #[test]
    fn older_default_bar_is_migrated_once_without_changing_custom_bars() {
        let old_default =
            r#"["file.view", "file.edit", "file.copy", "file.move", "file.mkdir", "file.delete"]"#;
        let (directory, store) = open_legacy(&format!(
            "version = 2\nbutton_bar = {old_default}\nfuture = 'keep'\n"
        ));
        assert_eq!(store.config().button_bar, Config::default().button_bar);
        assert_eq!(store.get("future").unwrap().unwrap().as_str(), Some("keep"));
        let saved = read(directory.path(), ConfigFile::Settings);
        assert!(saved.contains(&format!("version = {}", migrate::CURRENT_CONFIG_VERSION)));
        let reopened = ConfigStore::open_at(directory.path()).unwrap();
        assert_eq!(reopened.config().button_bar, Config::default().button_bar);

        let (_directory, versionless) = open_legacy(&format!("button_bar = {old_default}\n"));
        assert_eq!(
            versionless.config().button_bar,
            Config::default().button_bar
        );

        for custom in [
            "[]",
            r#"["file.copy"]"#,
            r#"["file.edit", "file.view", "file.copy", "file.move", "file.mkdir", "file.delete"]"#,
            r#"["help.contents", "file.view", "file.edit", "file.copy", "file.move", "file.mkdir", "file.delete"]"#,
        ] {
            let (directory, loaded) = open_legacy(&format!("version = 2\nbutton_bar = {custom}\n"));
            let expected: toml::Value = toml::from_str(&format!("button_bar = {custom}")).unwrap();
            assert_eq!(
                loaded.get("button_bar").unwrap(),
                expected.get("button_bar").cloned()
            );
            assert_eq!(
                ConfigStore::open_at(directory.path())
                    .unwrap()
                    .get("button_bar")
                    .unwrap(),
                expected.get("button_bar").cloned()
            );
        }

        let (_directory, loaded) =
            open_legacy(&format!("version = 3\nbutton_bar = {old_default}\n"));
        assert_eq!(loaded.config().button_bar.len(), 6);
    }

    #[test]
    fn saved_patterns_default_save_edit_and_reload() {
        use crate::{Pattern, PatternKind, SavedPattern};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        assert_eq!(store.config().patterns.saved.len(), 4);
        let mut saved = store.config().patterns.saved.clone();
        saved.remove(0);
        saved.push(SavedPattern::new(
            "Numbered",
            &Pattern {
                kind: PatternKind::Regex,
                text: r"^file[0-9]+\.txt$".to_owned(),
                case_sensitive: false,
            },
        ));
        store.set("patterns.saved", &saved).unwrap();
        store.save().unwrap();
        let text = read(&path, ConfigFile::Settings);
        assert!(text.contains("[[patterns.saved]]"), "{text}");
        assert!(text.contains("kind = \"regex\""), "{text}");
        let reopened = ConfigStore::open_at(&path).unwrap();
        assert_eq!(reopened.config().patterns.saved, saved);

        // Deleting every pattern stays deleted instead of restoring defaults.
        let mut store = ConfigStore::open_at(&path).unwrap();
        store
            .set("patterns.saved", Vec::<SavedPattern>::new())
            .unwrap();
        store.save().unwrap();
        let reopened = ConfigStore::open_at(&path).unwrap();
        assert_eq!(reopened.config().patterns.saved.len(), 0);
    }

    #[test]
    fn color_rules_save_and_reload_from_the_root_config() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        let rules = vec![super::super::ColorRuleConfig {
            mask: "*.rs".to_owned(),
            css_class: "entry-color-accent".to_owned(),
        }];
        store.set("color_rules", &rules).unwrap();
        store.save().unwrap();

        let reopened = ConfigStore::open_at(path).unwrap();
        assert_eq!(reopened.config().color_rules, rules);
    }

    #[test]
    fn missing_fields_use_defaults_and_unknown_fields_round_trip() {
        let (directory, store) = open_legacy(
            "version = 2\nfuture_root = \"retained\"\n[appearance]\nfuture_nested = 42\n",
        );
        assert!(store.config().appearance.show_toolbar);
        assert!(store.config().general.confirm_delete);
        assert_eq!(
            store.get("future_root").unwrap().unwrap().as_str(),
            Some("retained")
        );
        store.save().unwrap();
        let saved = read(directory.path(), ConfigFile::Settings);
        assert!(saved.contains("future_root = \"retained\""));
        assert!(saved.contains("future_nested = 42"));
    }

    #[test]
    fn dotted_set_validates_and_updates_known_values() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open(Some(directory.path())).unwrap();
        store.set("appearance.show_toolbar", false).unwrap();
        assert_eq!(
            store
                .get("appearance.show_toolbar")
                .unwrap()
                .unwrap()
                .as_bool(),
            Some(false)
        );
        assert!(
            store
                .set("appearance.show_toolbar", "not a boolean")
                .is_err()
        );
        assert!(!store.config().appearance.show_toolbar);
        store.save().unwrap();
        let reopened = ConfigStore::open_at(store.dir()).unwrap();
        assert!(!reopened.config().appearance.show_toolbar);
    }

    #[test]
    fn association_extension_migrates_to_mask_and_editor_command_round_trips() {
        let (directory, store) = open_legacy(
            "version = 2\n[general]\neditor_cmd = \"editor --wait\"\n[[associations]]\nextension = \"*.txt\"\ncommand = \"viewer %f\"\n",
        );
        assert_eq!(store.config().general.editor_cmd, "editor --wait");
        assert_eq!(store.config().associations[0].mask, "*.txt");
        store.save().unwrap();
        let saved = read(directory.path(), ConfigFile::Desktop);
        assert!(saved.contains("mask = \"*.txt\""));
        assert!(saved.contains("editor_cmd = \"editor --wait\""));
        assert!(!saved.contains("extension = "));
    }

    #[test]
    fn corrupt_toml_falls_back_to_defaults_and_is_backed_up() {
        let (directory, store) = open_legacy("broken = [");
        assert!(store.config().appearance.show_toolbar);
        assert!(store.diagnostic().is_some());
        assert_eq!(
            fs::read_to_string(directory.path().join("lcmd.toml.bak")).unwrap(),
            "broken = ["
        );
    }

    #[test]
    fn one_unknown_value_loses_only_itself() {
        let directory = tempfile::tempdir().unwrap();
        let settings = r#"
[appearance]
show_toolbar = false
[tool_windows]
preferences = "window"
sync = "separate_window"
[viewer]
open_in = 7
[[associations]]
mask = "*.txt"
command = "viewer %f"
[[associations]]
mask = 5
command = "other %f"
"#;
        let text = format!("version = {}\n{settings}", migrate::CURRENT_CONFIG_VERSION);
        fs::write(directory.path().join("settings.toml"), &text).unwrap();
        let store = ConfigStore::open_at(directory.path()).unwrap();
        assert!(store.diagnostic().is_some());
        let (config, defaults) = (store.config(), Config::default());
        assert!(!config.appearance.show_toolbar);
        assert_eq!(
            config.tool_windows.preferences,
            defaults.tool_windows.preferences
        );
        assert_ne!(config.tool_windows.sync, defaults.tool_windows.sync);
        assert_eq!(config.viewer, defaults.viewer);
        // A rule that cannot be read is left out whole.
        assert_eq!(config.associations.len(), 1);
        assert_eq!(config.associations[0].mask, "*.txt");
        // Nothing is written yet, and the original is kept.
        for name in ["settings.toml", "settings.toml.bak"] {
            assert_eq!(
                fs::read_to_string(directory.path().join(name)).unwrap(),
                text
            );
        }
    }

    #[test]
    fn settings_of_an_unsupported_version_are_not_read_in_part() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("settings.toml"),
            "version = 9999\n[appearance]\nshow_toolbar = false\n",
        )
        .unwrap();
        let store = ConfigStore::open_at(directory.path()).unwrap();
        assert!(store.diagnostic().is_some());
        let mut expected = Config::default();
        expected.general.show_hidden = true;
        assert_eq!(store.config(), &expected);
    }

    #[test]
    fn one_corrupt_file_loses_only_its_own_settings() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open_at(directory.path()).unwrap();
        store.set("appearance.show_toolbar", false).unwrap();
        store.set("terminal.shell", "/bin/fish").unwrap();
        store.save().unwrap();
        fs::write(directory.path().join("desktop.toml"), "broken = [").unwrap();
        let store = ConfigStore::open_at(directory.path()).unwrap();
        assert!(store.diagnostic().is_some());
        assert!(!store.config().appearance.show_toolbar);
        assert_eq!(
            store.config().terminal.shell,
            Config::default().terminal.shell
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("desktop.toml.bak")).unwrap(),
            "broken = ["
        );
    }

    /// A fresh configuration with `broken` written over one of its files.
    fn with_broken(file: &str, broken: &str) -> (tempfile::TempDir, ConfigStore) {
        let directory = tempfile::tempdir().unwrap();
        ConfigStore::open_at(directory.path()).unwrap();
        fs::write(directory.path().join(file), broken).unwrap();
        let store = ConfigStore::open_at(directory.path()).unwrap();
        (directory, store)
    }

    fn text(directory: &Path, name: &str) -> Option<String> {
        fs::read_to_string(directory.join(name)).ok()
    }

    #[test]
    fn a_broken_file_is_written_only_when_its_settings_change() {
        let broken = "# mine\ncolor_rules = []\n[[color_rules]]\nmask = \"*\"\n";
        let (directory, mut store) = with_broken("settings.toml", broken);
        let path = directory.path();
        // Quitting, and what is remembered in this and other files.
        store.save().unwrap();
        store.config_mut().layout.panel_ratio = 0.3;
        store.config_mut().pack.format = "7z".to_owned();
        store.set("terminal.shell", "/bin/fish").unwrap();
        store.set("command_palette_recent", ["file.copy"]).unwrap();
        store.save().unwrap();
        assert_eq!(text(path, "settings.toml").as_deref(), Some(broken));
        assert!(text(path, "desktop.toml").unwrap().contains("/bin/fish"));
        assert!(text(path, "state.toml").unwrap().contains("7z"));
        // A change of one of its settings writes it; the text is in the backup.
        store.set("appearance.show_toolbar", false).unwrap();
        store.save().unwrap();
        assert!(
            text(path, "settings.toml")
                .unwrap()
                .contains("show_toolbar = false")
        );
        assert_eq!(text(path, "settings.toml.bak").as_deref(), Some(broken));
        assert_eq!(text(path, "settings.toml.bak.1"), None);
    }

    #[test]
    fn a_backup_never_replaces_an_older_one() {
        let (directory, _store) = with_broken("settings.toml", "first = [");
        let path = directory.path();
        for (content, backup) in [
            ("first = [", "settings.toml.bak"),
            ("second = [", "settings.toml.bak.1"),
        ] {
            fs::write(path.join("settings.toml"), content).unwrap();
            // Two starts with the same text make one copy.
            for _ in 0..2 {
                let store = ConfigStore::open_at(path).unwrap();
                assert!(store.diagnostic().unwrap().contains(backup));
            }
            assert_eq!(text(path, backup).as_deref(), Some(content));
        }
        assert_eq!(
            text(path, "settings.toml.bak").as_deref(),
            Some("first = [")
        );
        assert_eq!(text(path, "settings.toml.bak.2"), None);
        // Text edited while lcmd runs is kept too before it is replaced.
        let mut store = ConfigStore::open_at(path).unwrap();
        fs::write(path.join("settings.toml"), "third = [").unwrap();
        store.set("appearance.show_toolbar", false).unwrap();
        store.save().unwrap();
        assert_eq!(
            text(path, "settings.toml.bak.2").as_deref(),
            Some("third = [")
        );
    }

    #[test]
    fn the_message_names_the_file_the_line_and_the_fault() {
        let (directory, store) = with_broken("desktop.toml", "version = 5\n[general]\nx = [\n");
        let message = store.diagnostic().unwrap().to_owned();
        let path = directory.path().join("desktop.toml");
        for part in [
            format!("{}, line ", path.display()),
            "Default settings are used until the file is fixed.".to_owned(),
            format!("{}.bak", path.display()),
        ] {
            assert!(message.contains(&part), "{part} not in {message}");
        }
        let text = format!(
            "version = {}\n\n[appearance]\nshow_toolbar = 7\n",
            migrate::CURRENT_CONFIG_VERSION
        );
        let (_directory, store) = with_broken("settings.toml", &text);
        let message = store.diagnostic().unwrap();
        assert!(message.contains("settings.toml, line 4: "), "{message}");
        assert!(message.contains("boolean"), "{message}");

        let (_directory, store) = with_broken("settings.toml", "a = [");
        assert!(
            store
                .diagnostic()
                .unwrap()
                .contains("settings.toml, line 1: ")
        );
    }

    #[test]
    fn a_file_that_is_not_utf_8_or_of_a_newer_version_leaves_the_others() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let mut store = ConfigStore::open_at(path).unwrap();
        store.set("terminal.shell", "/bin/fish").unwrap();
        store.save().unwrap();
        for broken in [&b"a = 1\n\xff"[..], b"version = 9999\n"] {
            fs::write(path.join("settings.toml"), broken).unwrap();
            let store = ConfigStore::open_at(path).unwrap();
            assert_eq!(store.config().terminal.shell, "/bin/fish");
            assert!(store.diagnostic().unwrap().contains("settings.toml"));
            store.save().unwrap();
            assert_eq!(fs::read(path.join("settings.toml")).unwrap(), broken);
        }
    }

    #[test]
    fn saved_passwords_survive_a_broken_secrets_or_machine_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let mut store = ConfigStore::open_at(path).unwrap();
        let mut location =
            crate::network::NetworkLocation::new("Work", "sftp://files.test/").unwrap();
        location.secret = Some("v1:sealed".to_owned());
        store.config_mut().network.locations = vec![location.clone()];
        store.save().unwrap();
        let machine = text(path, "machine.toml").unwrap();
        let secrets = text(path, "secrets.toml").unwrap();

        // Broken secrets: left alone, whatever else changes.
        let broken = format!("{secrets}[[\n");
        fs::write(path.join("secrets.toml"), &broken).unwrap();
        let mut store = ConfigStore::open_at(path).unwrap();
        store.set("appearance.show_toolbar", false).unwrap();
        store.set("network.connect_timeout_seconds", 5).unwrap();
        store.save().unwrap();
        assert_eq!(text(path, "secrets.toml"), Some(broken));
        assert!(text(path, "machine.toml").unwrap().contains("files.test"));

        // Broken locations: the passwords stay, also after a change of them.
        fs::write(path.join("secrets.toml"), &secrets).unwrap();
        fs::write(path.join("machine.toml"), format!("{machine}[[\n")).unwrap();
        let mut store = ConfigStore::open_at(path).unwrap();
        store.save().unwrap();
        assert_eq!(text(path, "secrets.toml"), Some(secrets.clone()));
        store.set("network.connect_timeout_seconds", 5).unwrap();
        store.save().unwrap();
        assert!(text(path, "secrets.toml").unwrap().contains("v1:sealed"));
        // The locations put back find their passwords again.
        fs::write(path.join("machine.toml"), machine).unwrap();
        let store = ConfigStore::open_at(path).unwrap();
        assert_eq!(store.config().network.locations, [location]);
    }

    #[test]
    fn empty_lists_of_tables_are_not_written() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let mut store = ConfigStore::open_at(path).unwrap();
        store.config_mut().rename = crate::RenameConfig::default();
        store.save().unwrap();
        let defaults = toml::Value::try_from(Config::default()).unwrap();
        let written: String = ConfigFile::ALL
            .into_iter()
            .map(|file| read(path, file))
            .collect();
        for list in OMITTED_WHEN_EMPTY {
            let name = list[list.len() - 1];
            assert!(!written.contains(&format!("{name} = []")), "{name}");
            // Omitting is right only for a list that is empty by default.
            let default = list
                .iter()
                .try_fold(&defaults, |value, key| value.get(*key));
            assert!(
                default
                    .and_then(toml::Value::as_array)
                    .is_some_and(Vec::is_empty),
                "{name}"
            );
        }
        // A list that is empty against its default stays empty.
        store.config_mut().programs.rules.clear();
        store.config_mut().patterns.saved.clear();
        store.config_mut().toolbar.clear();
        store.config_mut().view_modes.clear();
        store.save().unwrap();
        let reopened = ConfigStore::open_at(path).unwrap();
        assert_eq!(reopened.config(), store.config());
        // Files of older versions have the empty lists: they are read.
        fs::write(path.join("settings.toml"), "color_rules = []\n").unwrap();
        assert_eq!(ConfigStore::open_at(path).unwrap().diagnostic(), None);
    }

    #[test]
    fn every_example_of_the_extending_page_can_be_appended() {
        let page = include_str!("../../../../docs/extending/README.md");
        let examples: Vec<&str> = page
            .split("```toml\n")
            .skip(1)
            .filter_map(|rest| rest.split("```").next())
            // The other one is a `skin.toml`.
            .filter(|example| example.starts_with("[["))
            .collect();
        assert_eq!(examples.len(), 2);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        ConfigStore::open_at(path).unwrap();
        for example in examples {
            let settings = read(path, ConfigFile::Settings);
            fs::write(path.join("settings.toml"), format!("{settings}\n{example}")).unwrap();
            let store = ConfigStore::open_at(path).unwrap();
            assert_eq!(store.diagnostic(), None, "{example}");
            store.save().unwrap();
            let reopened = ConfigStore::open_at(path).unwrap();
            assert_eq!(reopened.diagnostic(), None, "{example}");
            assert_eq!(reopened.config(), store.config());
        }
        let store = ConfigStore::open_at(path).unwrap();
        assert_eq!(store.config().color_rules.len(), 1);
        assert_eq!(store.config().user_commands.len(), 1);
    }

    #[test]
    fn interrupted_atomic_write_leaves_previous_file_intact() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "previous").unwrap();
        let result = atomic_write_with(&path, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated interruption"))
        });

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "previous");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_language_can_be_read_without_opening_the_store() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().to_path_buf();
        assert_eq!(ConfigStore::peek_language(Some(&directory)), None);
        fs::write(
            directory.join(CONFIG_FILE_NAME),
            "[interface]\nlanguage = \"cs\"\n",
        )
        .unwrap();
        assert_eq!(
            ConfigStore::peek_language(Some(&directory)).as_deref(),
            Some("cs")
        );
        fs::write(directory.join(CONFIG_FILE_NAME), "not toml [").unwrap();
        assert_eq!(ConfigStore::peek_language(Some(&directory)), None);
        fs::write(
            directory.join("settings.toml"),
            "[interface]\nlanguage = \"de\"\n",
        )
        .unwrap();
        assert_eq!(
            ConfigStore::peek_language(Some(&directory)).as_deref(),
            Some("de")
        );
    }

    /// A configuration with a non-default value in every category.
    fn customized() -> Config {
        let mut config = Config::default();
        config.appearance.theme = "dark".to_owned();
        config.appearance.fonts.viewer.family = "Fira Code".to_owned();
        config.appearance.file_icon_theme = "Papirus".to_owned();
        config.appearance.accent_color = "teal".to_owned();
        config.terminal.shell = "/bin/fish".to_owned();
        config.terminal.height = 321;
        config.general.editor_cmd = "kate".to_owned();
        config.general.confirm_delete = false;
        config.file_ops.buffer_size_kib = 4096;
        config.file_ops.sync_follow_links = true;
        config.layout.panel_ratio = 0.3;
        config.places.bookmarks.push(crate::BookmarkConfig {
            location: "/srv/data".to_owned(),
            label: "Data".to_owned(),
        });
        config.pack.format = "tar.gz".to_owned();
        config.disk_usage.top = 77;
        config
            .keymap
            .bindings
            .insert("file.copy".to_owned(), vec!["F9".to_owned()]);
        config.toolbar = vec!["back".to_owned()];
        config
            .extra
            .insert("future_root".to_owned(), toml::Value::Integer(1));
        config
    }

    fn assert_in(directory: &Path, file: ConfigFile, present: &[&str], absent: &[&str]) {
        let text = read(directory, file);
        for needle in present {
            assert!(
                text.contains(needle),
                "{needle} missing from {}:\n{text}",
                file.file_name()
            );
        }
        for needle in absent {
            assert!(
                !text.contains(needle),
                "{needle} wrongly in {}:\n{text}",
                file.file_name()
            );
        }
    }

    #[test]
    fn the_default_and_a_customized_config_split_into_the_files_and_load_back() {
        for config in [Config::default(), customized()] {
            let directory = tempfile::tempdir().unwrap();
            let mut store = ConfigStore::open_at(directory.path()).unwrap();
            *store.config_mut() = config.clone();
            store.save().unwrap();
            for file in [
                ConfigFile::Settings,
                ConfigFile::Desktop,
                ConfigFile::Machine,
                ConfigFile::State,
            ] {
                let text = read(directory.path(), file);
                assert!(text.starts_with('#'), "{} has a header", file.file_name());
            }
            assert!(!directory.path().join("secrets.toml").exists());
            assert_eq!(
                ConfigStore::open_at(directory.path()).unwrap().config(),
                &config
            );
            // No file is left from a temporary write.
            assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 4);
        }
        let directory = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open_at(directory.path()).unwrap();
        *store.config_mut() = customized();
        store.save().unwrap();
        let path = directory.path();
        assert_in(
            path,
            ConfigFile::Settings,
            &[
                "theme = \"dark\"",
                "[keymap",
                "confirm_delete = false",
                "future_root = 1",
                "accent_color = \"teal\"",
            ],
            &[
                "Papirus",
                "Fira Code",
                "fish",
                "kate",
                "/srv/data",
                "buffer_size_kib",
                "tar.gz",
                "panel_ratio",
            ],
        );
        assert_in(
            path,
            ConfigFile::Desktop,
            &[
                "Fira Code",
                "/bin/fish",
                "editor_cmd = \"kate\"",
                "file_icon_theme = \"Papirus\"",
            ],
            &["theme = \"dark\"", "/srv/data", "buffer_size_kib"],
        );
        assert_in(
            path,
            ConfigFile::Machine,
            &["/srv/data", "buffer_size_kib = 4096"],
            &["theme = \"dark\"", "Fira Code", "tar.gz"],
        );
        assert_in(
            path,
            ConfigFile::State,
            &[
                "tar.gz",
                "panel_ratio = 0.3",
                "height = 321",
                "top = 77",
                "sync_follow_links = true",
            ],
            &["theme", "/srv/data", "keymap"],
        );
    }

    #[test]
    fn the_state_file_lives_in_the_state_folder() {
        let config = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open_in(config.path(), state.path()).unwrap();
        store.config_mut().pack.format = "7z".to_owned();
        store.save().unwrap();
        assert!(state.path().join("state.toml").exists());
        assert!(!config.path().join("state.toml").exists());
        assert!(config.path().join("settings.toml").exists());
        assert!(!state.path().join("settings.toml").exists());
        let reopened = ConfigStore::open_in(config.path(), state.path()).unwrap();
        assert_eq!(reopened.config().pack.format, "7z");
    }

    #[test]
    fn an_old_single_file_is_split_once_and_kept_as_a_backup() {
        let old = "version = 5\nfuture_root = \"x\"\nbutton_bar = [\"file.copy\"]\n\
            [appearance]\ntheme = \"light\"\nfuture_nested = 3\n[appearance.fonts.viewer]\nfamily = \"Mono\"\n\
            [terminal]\nshell = \"/bin/zsh\"\nheight = 99\n\
            [[places.bookmarks]]\nlocation = \"/mnt\"\nlabel = \"Mnt\"\n\
            [pack]\nformat = \"zip\"\n";
        let (directory, store) = open_legacy(old);
        let path = directory.path();
        // Migrated to the current version on the way.
        let mut expected: Config = toml::from_str(old).unwrap();
        expected.version = migrate::CURRENT_CONFIG_VERSION;
        // The file does not say, so hidden files stay shown.
        expected.general.show_hidden = true;
        assert_eq!(store.config(), &expected);
        assert!(!path.join("lcmd.toml").exists());
        assert_eq!(fs::read_to_string(path.join("lcmd.toml.bak")).unwrap(), old);
        assert_in(
            path,
            ConfigFile::Settings,
            &[
                "future_root",
                "future_nested = 3",
                "theme = \"light\"",
                "file.copy",
            ],
            &["Mono", "zsh", "/mnt"],
        );
        assert_in(
            path,
            ConfigFile::Desktop,
            &["Mono", "/bin/zsh"],
            &["future_root", "/mnt"],
        );
        assert_in(path, ConfigFile::Machine, &["/mnt"], &["Mono"]);
        assert_in(
            path,
            ConfigFile::State,
            &["height = 99", "[pack]"],
            &["zsh"],
        );
        let reopened = ConfigStore::open_at(path).unwrap();
        assert_eq!(reopened.config(), &expected);
        // A second old file never overwrites the first backup.
        fs::write(path.join("lcmd.toml"), "x = 1").unwrap();
        assert_eq!(ConfigStore::open_at(path).unwrap().config(), &expected);
        assert!(path.join("lcmd.toml").exists(), "ignored, not touched");
    }

    #[test]
    fn the_split_files_win_over_a_leftover_old_file() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open_at(directory.path()).unwrap();
        store.set("appearance.theme", "dark").unwrap();
        store.save().unwrap();
        fs::write(
            directory.path().join("lcmd.toml"),
            "[appearance]\ntheme = \"light\"\n",
        )
        .unwrap();
        let reopened = ConfigStore::open_at(directory.path()).unwrap();
        assert_eq!(reopened.config().appearance.theme, "dark");
    }

    #[test]
    fn a_misplaced_key_is_read_and_moved_on_the_next_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        // The files that should hold these keys do not mention them.
        fs::write(path.join("desktop.toml"), "version = 5\n").unwrap();
        fs::write(
            path.join("settings.toml"),
            "version = 5\n[terminal]\nshell = \"/bin/fish\"\n[places]\n[[places.bookmarks]]\nlocation = \"/x\"\nlabel = \"X\"\n",
        )
        .unwrap();
        fs::write(path.join("state.toml"), "[appearance]\ntheme = \"dark\"\n").unwrap();
        let store = ConfigStore::open_at(path).unwrap();
        assert_eq!(store.config().terminal.shell, "/bin/fish");
        assert_eq!(store.config().places.bookmarks.len(), 1);
        assert_eq!(store.config().appearance.theme, "dark");
        store.save().unwrap();
        assert_in(
            path,
            ConfigFile::Settings,
            &["theme = \"dark\""],
            &["fish", "/x"],
        );
        assert_in(path, ConfigFile::Desktop, &["/bin/fish"], &[]);
        assert_in(path, ConfigFile::Machine, &["/x"], &[]);
        assert_in(path, ConfigFile::State, &[], &["theme"]);
    }

    #[test]
    fn saved_passwords_go_to_their_own_file_only() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open_at(directory.path()).unwrap();
        let location: crate::network::NetworkLocation = toml::from_str(
            "id = \"0123456789abcdef0123456789abcdef\"\nname = \"NAS\"\nuri = \"sftp://nas\"\ncredential = \"encrypted\"\nsecret = \"v1:AAAA\"\n",
        )
        .unwrap();
        assert_eq!(location.secret.as_deref(), Some("v1:AAAA"));
        store.config_mut().network.locations.push(location);
        store.save().unwrap();
        let path = directory.path();
        assert_in(
            path,
            ConfigFile::Secrets,
            &["v1:AAAA", "0123456789abcdef0123456789abcdef"],
            &["NAS"],
        );
        for file in [ConfigFile::Settings, ConfigFile::Desktop, ConfigFile::State] {
            assert_in(path, file, &[], &["v1:AAAA", "NAS"]);
        }
        assert_in(path, ConfigFile::Machine, &["NAS"], &["v1:AAAA"]);
        let reopened = ConfigStore::open_at(path).unwrap();
        assert_eq!(reopened.config(), store.config());
    }

    #[test]
    fn unchanged_files_are_not_rewritten() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open_at(directory.path()).unwrap();
        store.save().unwrap();
        let machine = directory.path().join("machine.toml");
        let before = fs::metadata(&machine).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        store.config_mut().appearance.theme = "dark".to_owned();
        store.save().unwrap();
        assert_eq!(fs::metadata(&machine).unwrap().modified().unwrap(), before);
        assert_in(
            directory.path(),
            ConfigFile::Settings,
            &["theme = \"dark\""],
            &[],
        );
    }
}
