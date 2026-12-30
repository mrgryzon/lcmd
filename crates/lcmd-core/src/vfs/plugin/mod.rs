//! File systems and network locations from plugins (`docs/PLUGIN_PROTOCOL.md`,
//! "File systems"): one [`Vfs`] for all places of all plugins.
//!
//! [`PluginFileSystems`] holds it. Its places have URIs of their own
//! ([`PluginPlace`]), so they go to [`super::VfsRegistry::register_scheme`] with
//! [`SCHEME`] once and stay there, whatever plugins come and go.
//!
//! **Trust.** A plugin runs only when its id is in the list given to
//! [`PluginFileSystems::set_enabled`], which is empty at first; that is checked
//! again before every request. A place of a plugin that is turned off, or missing,
//! has an error that says so and starts nothing.
//!
//! **What a plugin says is untrusted.** [`listing`] checks names and bounds how many
//! there are, [`content`] compares the length of files with what was announced.
//! Copying out goes through the checks for all remote places.
//!
//! **Questions.** The user is asked during [`PluginFileSystems::connect`] only. In all
//! other requests a plugin gets what is known already or an error, for which
//! [`needs_connect`] is true; the app then offers to connect. Passwords come from the
//! keyring through [`PluginFileSystemOptions::saved_password`] and are kept in
//! memory, never in a URI, the settings or an error.

mod content;
mod forms;
mod listing;
mod place;
mod request;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use lcmd_plugin_host::protocol::filesystem::{
    Ability, CONNECT, COPY, CREATE_FOLDER, FileSystemType, REMOVE, RENAME, RemoveParams, SET,
    SPACE, SetParams, SettingProblem, Space, TargetParams,
};
use lcmd_plugin_host::protocol::form::FormReply;
use lcmd_plugin_host::{PluginError, PluginHost};
use serde_json::Value;

pub use forms::{AnswerMemory, FormQuestion, field_at_fault, merge_settings};
pub(crate) use forms::{CommandForms, CommandPlace};
pub use lcmd_plugin_host::protocol::message::AskChoice;
pub use place::{PluginPlace, SCHEME, is_plugin_uri};
pub use request::form_passwords;

use super::archive::plugin::FreeSpace as FreeBytes;
use super::{
    CancelToken, CaseSensitivity, FsInfo, FsKind, FsTraits, NameRules, PermissionModel,
    ReadOnlyFolders, ReadOnlyReason, ReadSeek, Vfs, VfsCaps, WriteOpts,
};
use crate::i18n::gettext;
use crate::secret::Password;
use crate::{Entry, Location, VfsError};
use lcmd_vfs::error::Explained;
use lcmd_vfs::vfs::FreeSpace;

use request::{Interactive, SignIn, Target, Turns, lock, needs_user, sign_in_key};

/// The saved password of a place, by the key the plugin gave it (normally none).
/// Called on a thread that may wait.
pub type SavedPassword = Arc<dyn Fn(&PluginPlace, Option<&str>) -> Option<Password> + Send + Sync>;

/// What the system and the app add to [`PluginFileSystems`].
#[derive(Clone, Default)]
pub struct PluginFileSystemOptions {
    /// Without it temporary copies are made without looking for room first.
    pub free_space: Option<FreeBytes>,
    /// Without it only passwords the user types while lcmd runs are known.
    pub saved_password: Option<SavedPassword>,
}

/// A connection the user saved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginConnection {
    /// Stays the same as long as the user keeps it.
    pub id: String,
    /// To show; empty for that of the file system.
    pub name: String,
    /// The id of the plugin.
    pub plugin: String,
    /// The file system of the plugin.
    pub scheme: String,
    /// By the keys of the form's fields; what does not fit them is reported when
    /// the place is opened. Never the password.
    pub settings: BTreeMap<String, Value>,
    /// Answers to keep, from [`Connected::answers`].
    pub answers: BTreeMap<String, String>,
}

/// A file system a plugin that is turned on offers.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginFileSystem {
    /// The id of the plugin.
    pub plugin: String,
    /// Its name, in the user's language.
    pub plugin_name: String,
    /// What such a place is called, in the user's language.
    pub label: String,
    /// With the form of a connection.
    pub spec: FileSystemType,
}

/// A plugin asks for a password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordQuestion {
    /// The name of the plugin, which the dialog must show.
    pub plugin: String,
    /// The name of the connection, or of the file system.
    pub place: String,
    /// Which one, when the place needs several: chosen by the plugin, not to be
    /// shown.
    pub key: Option<String>,
    /// What the plugin says about it: plain text.
    pub prompt: Option<String>,
    /// The last one was refused.
    pub wrong: bool,
}

/// A plugin asks the user to choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceQuestion {
    /// The name of the plugin, which the dialog must show.
    pub plugin: String,
    /// The name of the connection, or of the file system.
    pub place: String,
    /// Plain text from the plugin, like all that follows.
    pub title: String,
    pub text: String,
    pub choices: Vec<AskChoice>,
}

/// The answer to a [`PasswordQuestion`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GivenPassword {
    pub password: Password,
    /// The user wants this one to be kept: see [`Connected::passwords`].
    pub remember: bool,
}

impl GivenPassword {
    /// One that is known only while lcmd runs.
    #[must_use]
    pub fn for_now(password: Password) -> Self {
        Self {
            password,
            remember: false,
        }
    }
}

/// Shows the questions of a plugin. Called on a thread that may wait, also for
/// several places at once; `cancel` is cancelled when the answer is not needed any
/// more, and the dialog should close then.
pub trait Questions: Send + Sync {
    /// The password; `None` when the user declines.
    fn password(&self, question: &PasswordQuestion, cancel: &CancelToken) -> Option<GivenPassword>;
    /// The id of a choice; `None` when the user declines.
    fn choose(&self, question: &ChoiceQuestion, cancel: &CancelToken) -> Option<String>;
    /// The answers of a form, passwords included; `None` when the user cancels, and
    /// where no forms are shown. They are checked again before the plugin gets them.
    fn form(&self, question: &FormQuestion, cancel: &CancelToken) -> Option<FormReply> {
        let _ = (question, cancel);
        None
    }
}

/// What the user answered for a place, for the app to keep: it is remembered only
/// until lcmd ends otherwise. Also what they answered while an earlier attempt to
/// connect failed, or was given up: they are not asked again.
#[derive(Debug, Default)]
pub struct Connected {
    /// The passwords the user typed and wants to keep, by the key the plugin gave
    /// (normally `None`). Each once, and none that was refused.
    pub passwords: BTreeMap<Option<String>, Password>,
    /// For [`PluginConnection::answers`], added to those there.
    pub answers: BTreeMap<String, String>,
}

/// The places of the plugins of a [`PluginHost`].
#[derive(Clone)]
pub struct PluginFileSystems {
    shared: Arc<Shared>,
}

pub(crate) struct Shared {
    host: Arc<PluginHost>,
    options: PluginFileSystemOptions,
    enabled: RwLock<BTreeSet<String>>,
    connections: RwLock<Vec<Arc<PluginConnection>>>,
    /// 0: none.
    copy_limit: AtomicU64,
    turns: Turns,
    sign_ins: Mutex<HashMap<String, SignIn>>,
    /// Folders in which less is possible than the manifest says, by URI.
    limits: Mutex<HashMap<String, VfsCaps>>,
}

/// The most folders whose limits are remembered; then it starts anew.
const MAX_LIMITS: usize = 10_000;

impl Shared {
    fn is_enabled(&self, plugin: &str) -> bool {
        self.enabled
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(plugin)
    }

    fn connection(&self, place: &PluginPlace, id: &str) -> Option<Arc<PluginConnection>> {
        self.connections
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|saved| {
                saved.id == id && saved.plugin == place.plugin && saved.scheme == place.scheme
            })
            .cloned()
    }

    fn copy_limit(&self) -> Option<u64> {
        Some(self.copy_limit.load(Ordering::Relaxed)).filter(|limit| *limit > 0)
    }

    fn set_limit(&self, folder: &PluginPlace, can: Option<BTreeSet<Ability>>) {
        let mut limits = lock(&self.limits);
        let folder = folder.to_uri();
        match can {
            Some(can) => {
                if limits.len() >= MAX_LIMITS {
                    limits.clear();
                }
                limits.insert(folder, caps(&can));
            }
            None => {
                limits.remove(&folder);
            }
        }
    }

    /// What is left of `caps` at `place`: the folders around it may allow less.
    fn limited(&self, place: &PluginPlace, mut caps: VfsCaps) -> VfsCaps {
        let limits = lock(&self.limits);
        if limits.is_empty() {
            return caps;
        }
        let mut folder = place.clone();
        loop {
            if let Some(limit) = limits.get(&folder.to_uri()) {
                // A restriction stays, whichever of the two has it.
                let keeps = (caps | *limit) & VfsCaps::KEEPS_FOLDERS;
                caps = (caps & *limit) | keeps;
            }
            if folder.path.pop().is_none() {
                return caps;
            }
        }
    }
}

impl PluginFileSystems {
    /// No plugin is turned on at first, and no connection is known.
    #[must_use]
    pub fn new(host: Arc<PluginHost>, options: PluginFileSystemOptions) -> Self {
        Self {
            shared: Arc::new(Shared {
                host,
                options,
                enabled: RwLock::default(),
                connections: RwLock::default(),
                copy_limit: AtomicU64::new(0),
                turns: Turns::default(),
                sign_ins: Mutex::default(),
                limits: Mutex::default(),
            }),
        }
    }

    #[must_use]
    pub fn host(&self) -> &Arc<PluginHost> {
        &self.shared.host
    }

    /// The file system for [`super::VfsRegistry::register_scheme`] with [`SCHEME`].
    #[must_use]
    pub fn vfs(&self) -> Arc<dyn Vfs> {
        Arc::new(PluginVfs(Arc::clone(&self.shared)))
    }

    /// Replaces the ids of the plugins the user has turned on. The others get no
    /// request from now on, and are stopped.
    pub fn set_enabled(&self, ids: impl IntoIterator<Item = String>) {
        let ids: BTreeSet<String> = ids.into_iter().collect();
        let old = std::mem::replace(
            &mut *self
                .shared
                .enabled
                .write()
                .unwrap_or_else(PoisonError::into_inner),
            ids.clone(),
        );
        for id in old.difference(&ids) {
            self.shared.host.stop(id);
        }
    }

    /// Replaces the saved connections. What the user answered for one that is gone
    /// or has other settings is forgotten.
    pub fn set_connections(&self, connections: impl IntoIterator<Item = PluginConnection>) {
        let new: Vec<_> = connections.into_iter().map(Arc::new).collect();
        let old = std::mem::replace(
            &mut *self
                .shared
                .connections
                .write()
                .unwrap_or_else(PoisonError::into_inner),
            new.clone(),
        );
        for saved in old {
            let same = new.iter().any(|new| {
                (&new.id, &new.plugin, &new.scheme, &new.settings)
                    == (&saved.id, &saved.plugin, &saved.scheme, &saved.settings)
            });
            if !same {
                self.forget_answers(&PluginPlace::root(
                    &saved.plugin,
                    &saved.scheme,
                    Some(&saved.id),
                ));
            }
        }
    }

    /// Forgets the passwords and answers for a place that are only in memory, for
    /// example after the user removed the saved password.
    pub fn forget_answers(&self, place: &PluginPlace) {
        lock(&self.shared.sign_ins).remove(&sign_in_key(place));
    }

    /// Forgets the answers for a place that are in memory, after the user
    /// removed the saved ones; its passwords stay.
    pub fn forget_choices(&self, place: &PluginPlace) {
        if let Some(sign_in) = lock(&self.shared.sign_ins).get_mut(&sign_in_key(place)) {
            sign_in.forget_choices();
        }
    }

    /// The largest file a temporary copy is made of (`None`: any).
    pub fn set_copy_limit(&self, limit: Option<u64>) {
        self.shared
            .copy_limit
            .store(limit.unwrap_or(0), Ordering::Relaxed);
    }

    /// The file systems of the plugins that are turned on and can run on this system,
    /// for the list of what can be added. Starts none of them.
    #[must_use]
    pub fn available(&self) -> Vec<PluginFileSystem> {
        let language = self.shared.host.language();
        let mut found = Vec::new();
        for plugin in self.shared.host.plugins() {
            let Ok(manifest) = &plugin.manifest else {
                continue;
            };
            if !self.shared.is_enabled(&plugin.id) || manifest.program().is_none() {
                continue;
            }
            for spec in manifest.file_systems() {
                found.push(PluginFileSystem {
                    plugin: plugin.id.clone(),
                    plugin_name: plugin.name(language),
                    label: spec.label_in(language).to_owned(),
                    spec,
                });
            }
        }
        found
    }

    /// Connects to the place `location` is in, with questions to the user. Waits, so
    /// not on the main thread.
    ///
    /// # Errors
    /// [`VfsError::Cancelled`] when the user declined to answer; otherwise why the
    /// place cannot be used.
    pub fn connect(
        &self,
        location: &Location,
        questions: Arc<dyn Questions>,
        cancel: &CancelToken,
    ) -> Result<Connected, VfsError> {
        let target = self.shared.target(location)?;
        let interactive = Arc::new(Interactive::new(questions));
        match target.call_interactive(CONNECT, &target.params(), cancel, &interactive) {
            Ok(_) => {}
            // It has nothing to connect to.
            Err(error) if error.is_unsupported() => {}
            Err(error) => return Err(error),
        }
        Ok(lock(&self.shared.sign_ins)
            .get_mut(&target.sign_in_key())
            .map(SignIn::take_kept)
            .unwrap_or_default())
    }

    /// How much room is left at `location`; asks the plugin.
    ///
    /// # Errors
    /// [`VfsError::Unsupported`] when the plugin cannot say it.
    pub fn free_space(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<FreeSpace, VfsError> {
        let target = self.shared.target(location)?;
        target.require(Ability::Space)?;
        let result = target.call(SPACE, &target.path_params(), cancel)?;
        let space: Space = target.parse(SPACE, result)?;
        Ok(FreeSpace {
            available: space.available,
            total: space.total.unwrap_or(space.available).max(space.available),
        })
    }
}

/// The id of the plugin whose place `location` is in, also inside an archive there.
#[must_use]
pub fn plugin_of(location: &Location) -> Option<String> {
    let mut location = location;
    while let Location::Archive { container, .. } = location {
        location = container;
    }
    PluginPlace::of(location).map(|place| place.plugin)
}

/// Whether the `settings` of a saved connection fit the form of `spec`; if not,
/// the key of the first field that does not and why.
///
/// # Errors
/// The field that is missing or has a value its form does not allow.
pub fn check_settings(
    spec: &FileSystemType,
    settings: &BTreeMap<String, toml::Value>,
) -> Result<(), (String, SettingProblem)> {
    let settings = settings
        .iter()
        .filter_map(|(key, value)| Some((key.clone(), serde_json::to_value(value).ok()?)))
        .collect();
    spec.settings(&settings)
        .map(drop)
        .map_err(|(field, problem)| (field.key.clone(), problem))
}

/// The last line a failed plugin wrote to its error output, safe to show (one
/// line of bounded length without control characters); `None` when `error` is
/// no failure of a plugin or it wrote nothing. The text is the plugin's own:
/// it is never markup.
#[must_use]
pub fn last_error_line(error: &VfsError) -> Option<String> {
    let mut next: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = next {
        if let Some(plugin) = current.downcast_ref::<PluginError>() {
            let line = plugin
                .output
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())?;
            return Some(lcmd_plugin_host::clean_text(line)).filter(|line| !line.is_empty());
        }
        // `source()` of an I/O error skips the error it holds.
        next = match current.downcast_ref::<std::io::Error>() {
            Some(io) => io
                .get_ref()
                .map(|inner| inner as &(dyn std::error::Error + 'static)),
            None => current.source(),
        };
    }
    None
}

/// Whether [`PluginFileSystems::connect`] can do something about `error`: a password
/// or an answer of the user is missing.
#[must_use]
pub fn needs_connect(error: &VfsError) -> bool {
    let VfsError::Io { source, .. } = error else {
        return false;
    };
    source
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<PluginError>())
        .and_then(PluginError::code)
        .is_some_and(needs_user)
}

fn caps(can: &BTreeSet<Ability>) -> VfsCaps {
    let mut caps = VfsCaps::READ;
    for ability in can {
        caps |= match ability {
            Ability::Write => VfsCaps::WRITE,
            Ability::AtomicWrite => VfsCaps::ATOMIC_REPLACE,
            Ability::Ranges => VfsCaps::SEEK,
            Ability::CreateFolder => VfsCaps::CREATE_DIR,
            Ability::Remove => VfsCaps::REMOVE,
            Ability::Rename => VfsCaps::RENAME,
            Ability::Move => VfsCaps::MOVE,
            Ability::Copy => VfsCaps::SERVER_SIDE_COPY,
            Ability::SetModified => VfsCaps::SET_TIMES,
            Ability::SetMode => VfsCaps::PERMISSIONS,
            // `RemoveFolder` only takes `KEEPS_FOLDERS` away (see `caps`).
            Ability::RemoveFolder | Ability::Append | Ability::Space => VfsCaps::empty(),
        };
    }
    if caps.intersects(VfsCaps::SET_TIMES | VfsCaps::PERMISSIONS) {
        caps |= VfsCaps::CHANGE_ATTRIBUTES;
    }
    if can.contains(&Ability::Remove) && !can.contains(&Ability::RemoveFolder) {
        caps |= VfsCaps::KEEPS_FOLDERS;
    }
    caps
}

const CHANGES: VfsCaps = VfsCaps::WRITE
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::RENAME)
    .union(VfsCaps::MOVE);

struct PluginVfs(Arc<Shared>);

impl Shared {
    fn target(self: &Arc<Self>, location: &Location) -> Result<Target, VfsError> {
        let Location::Remote { uri } = location else {
            return Err(VfsError::Unsupported);
        };
        if !is_plugin_uri(uri) {
            return Err(VfsError::Unsupported);
        }
        let place =
            PluginPlace::parse(uri).ok_or_else(|| VfsError::NotFound(location.to_string()))?;
        Target::find(self, place)
    }
}

impl PluginVfs {
    fn target(&self, location: &Location) -> Result<Target, VfsError> {
        self.0.target(location)
    }

    /// Two files or folders of one place; nothing else can be renamed or copied by a
    /// plugin.
    fn two(
        &self,
        method: &str,
        ability: Ability,
        from: &Location,
        to: &Location,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let source = self.target(from)?;
        source.require(ability)?;
        let to = PluginPlace::of(to).ok_or(VfsError::Unsupported)?;
        if !source.place.is_with(&to) || source.is_root() || to.path.is_empty() {
            return Err(VfsError::Unsupported);
        }
        let params = TargetParams {
            place: source.params(),
            path: source.place.request_path(),
            to: to.request_path(),
        };
        source
            .call(method, &params, cancel)
            .map(drop)
            .map_err(bare_unsupported)
    }

    fn set(
        &self,
        location: &Location,
        mode: Option<u32>,
        modified: Option<SystemTime>,
    ) -> Result<(), VfsError> {
        let target = self.target(location)?;
        if mode.is_some() {
            target.require(Ability::SetMode)?;
        }
        if modified.is_some() {
            target.require(Ability::SetModified)?;
        }
        let params = SetParams {
            place: target.params(),
            path: target.place.request_path(),
            modified: modified.map(listing::seconds),
            mode: mode.map(|mode| mode & 0o7777),
        };
        target
            .call(SET, &params, &CancelToken::default())
            .map(drop)
            .map_err(bare_unsupported)
    }
}

/// For requests whose "unsupported" only means that lcmd has to do without them.
fn bare_unsupported(error: VfsError) -> VfsError {
    if error.is_unsupported() {
        VfsError::Unsupported
    } else {
        error
    }
}

/// Refuses to delete a folder where the plugin cannot, before anything in it
/// is touched.
fn require_folder_removal(shared: &Shared, target: &Target) -> Result<(), VfsError> {
    let keeps = shared
        .limited(&target.place, caps(&target.spec.can))
        .contains(VfsCaps::KEEPS_FOLDERS);
    if keeps {
        return Err(VfsError::Io {
            location: target.place.to_uri(),
            source: Explained::into_io(
                gettext("Folders cannot be deleted here"),
                std::io::ErrorKind::Unsupported,
            ),
        });
    }
    Ok(())
}

fn remove_one(target: &Target, folder: bool, cancel: &CancelToken) -> Result<(), VfsError> {
    let params = RemoveParams {
        place: target.params(),
        path: target.place.request_path(),
        folder,
    };
    target.call(REMOVE, &params, cancel)?;
    cancel.add_progress(1);
    Ok(())
}

impl Vfs for PluginVfs {
    fn capabilities(&self) -> VfsCaps {
        // A file system may also have the restriction.
        caps(&Ability::ALL.iter().copied().collect()) | VfsCaps::KEEPS_FOLDERS
    }

    fn info(&self, location: &Location) -> FsInfo {
        let place = PluginPlace::of(location);
        let found = place
            .as_ref()
            .and_then(|place| self.0.host.found(&place.plugin));
        let spec = place.as_ref().and_then(|place| {
            let manifest = found.as_ref()?.manifest.as_ref().ok()?;
            manifest
                .file_systems()
                .into_iter()
                .find(|spec| spec.scheme == place.scheme)
        });
        let (Some(place), Some(spec)) = (place, spec) else {
            return FsInfo {
                kind: FsKind::from_static("plugin"),
                label: Cow::Borrowed(crate::n_!("Plugin")),
                ..FsInfo::basic(VfsCaps::READ)
            };
        };
        let caps = self.0.limited(&place, caps(&spec.can));
        FsInfo {
            kind: FsKind::new(format!("plugin/{}/{}", place.plugin, place.scheme)),
            label: Cow::Owned(spec.label_in(self.0.host.language()).to_owned()),
            caps,
            traits: FsTraits {
                case: if spec.ignores_case {
                    CaseSensitivity::InsensitivePreserving
                } else {
                    CaseSensitivity::Sensitive
                },
                names: NameRules::permissive(),
                permissions: if spec.can.contains(&Ability::SetMode) {
                    PermissionModel::Posix
                } else {
                    PermissionModel::None
                },
                mtime_resolution: Duration::from_secs(1),
                ..FsTraits::posix()
            },
            properties: crate::property::no_descriptors(),
            read_only: (!caps.intersects(CHANGES)).then_some(ReadOnlyReason::Backend),
        }
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        listing::list(&self.target(location)?, cancel, sink)
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.stat_with_cancel(location, &CancelToken::default())
    }

    fn stat_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        let target = self.target(location)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if target.is_root() {
            return Ok(listing::root(location));
        }
        let found = listing::stat(&target, cancel)?;
        Ok(listing::entry(found, location.clone()))
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.open_read_with_cancel(location, &CancelToken::default())
    }

    fn open_read_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        content::open(&self.target(location)?, cancel)
    }

    fn open_write(
        &self,
        location: &Location,
        _: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let target = self.target(location)?;
        target.require(Ability::Write)?;
        content::create(&target, None, &CancelToken::default())
    }

    fn open_write_with_cancel(
        &self,
        location: &Location,
        _: WriteOpts,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let target = self.target(location)?;
        target.require(Ability::Write)?;
        content::create(&target, None, cancel)
    }

    fn supports_append(&self, location: &Location) -> bool {
        self.target(location)
            .is_ok_and(|target| target.can(Ability::Write) && target.can(Ability::Append))
    }

    fn open_append(
        &self,
        location: &Location,
        offset: u64,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let target = self.target(location)?;
        target.require(Ability::Write)?;
        target.require(Ability::Append)?;
        content::create(&target, Some(offset), &CancelToken::default())
    }

    fn open_append_with_cancel(
        &self,
        location: &Location,
        offset: u64,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let target = self.target(location)?;
        target.require(Ability::Write)?;
        target.require(Ability::Append)?;
        content::create(&target, Some(offset), cancel)
    }

    fn remove_note(&self, location: &Location) -> Option<String> {
        let target = self.target(location).ok()?;
        let language = self.0.host.language();
        target.spec.remove_note_in(language).map(str::to_owned)
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        let target = self.target(location)?;
        target.require(Ability::CreateFolder)?;
        if target.is_root() {
            return Err(VfsError::already_exists(location));
        }
        target
            .call(
                CREATE_FOLDER,
                &target.path_params(),
                &CancelToken::default(),
            )
            .map(drop)
    }

    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        let target = self.target(location)?;
        target.require(Ability::Write)?;
        // Also for plugins that do not look at `new`.
        match self.stat(location) {
            Ok(_) => return Err(VfsError::already_exists(location)),
            Err(missing) if missing.is_not_found() => {}
            Err(error) => return Err(error),
        }
        content::create_new(&target)
    }

    fn set_modified(&self, location: &Location, modified: SystemTime) -> Result<(), VfsError> {
        self.set(location, None, Some(modified))
    }

    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        self.set(location, Some(mode), None)
    }

    fn set_entry_attributes(
        &self,
        location: &Location,
        mode: Option<u32>,
        modified: Option<SystemTime>,
    ) -> Result<(), VfsError> {
        self.set(location, mode, modified)
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        let cancel = CancelToken::default();
        if recursive {
            return self.remove_tree(location, ReadOnlyFolders::Ask, &cancel);
        }
        let target = self.target(location)?;
        target.require(Ability::Remove)?;
        if target.is_root() {
            return Err(VfsError::Unsupported);
        }
        let found = listing::stat(&target, &cancel)?;
        let folder = found.folder && found.link.is_none();
        if folder {
            require_folder_removal(&self.0, &target)?;
        }
        remove_one(&target, folder, &cancel)
    }

    fn remove_tree(
        &self,
        location: &Location,
        _: ReadOnlyFolders,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let target = self.target(location)?;
        target.require(Ability::Remove)?;
        if target.is_root() {
            return Err(VfsError::Unsupported);
        }
        let found = listing::stat(&target, cancel)?;
        if !found.folder || found.link.is_some() {
            return remove_one(&target, false, cancel);
        }
        require_folder_removal(&self.0, &target)?;
        // Folders are removed when they come up again, emptied.
        let mut pending = vec![(target, false)];
        while let Some((folder, emptied)) = pending.pop() {
            if emptied {
                remove_one(&folder, true, cancel)?;
                continue;
            }
            let mut entries = Vec::new();
            listing::list(&folder, cancel, &mut |batch| entries.extend(batch))?;
            pending.push((folder.clone(), true));
            for entry in entries {
                // Names of a listing are valid text.
                let child = folder.child(&entry.name.to_string_lossy());
                if entry.is_dir() {
                    pending.push((child, false));
                } else {
                    remove_one(&child, false, cancel)?;
                }
            }
        }
        Ok(())
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let same_folder = match (PluginPlace::of(from), PluginPlace::of(to)) {
            (Some(mut from), Some(mut to)) => {
                from.path.pop();
                to.path.pop();
                from == to
            }
            _ => false,
        };
        let ability = if same_folder {
            Ability::Rename
        } else {
            Ability::Move
        };
        self.two(RENAME, ability, from, to, &CancelToken::default())
    }

    fn copy_file(
        &self,
        from: &Location,
        to: &Location,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        self.two(COPY, Ability::Copy, from, to, cancel)
    }
}
