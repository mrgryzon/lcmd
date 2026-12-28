//! Archive types from plugins (`docs/PLUGIN_PROTOCOL.md`, "Archive types"): an
//! [`ArchiveFormat`] for each type of each plugin the user has turned on.
//!
//! [`PluginArchives`] makes the formats, [`super::ArchiveVfs::with_plugin_formats`]
//! takes them. They come after the built-in ones, so a plugin never gets a file
//! lcmd recognises itself.
//!
//! **Trust.** A plugin runs only when its id is in the list given to
//! [`PluginArchives::set_enabled`], which is empty at first; that is checked again
//! before every request. [`ArchiveFormat::detect`], and so everything that only
//! asks what a file is, never talks to a plugin: that begins when an archive is
//! listed.
//!
//! **What a plugin says is untrusted.** Its members go through [`IndexBuilder`]
//! like those of any archive (names, ratios, caps, count); [`listing`] bounds what
//! that does not see. Data goes through the member reader of
//! [`super::ArchiveVfs`] (size, CRC-32), and [`stream`] withholds the last bytes
//! of a member until the plugin said that it is complete.
//!
//! **Passwords.** The plugin asks while it works; the answer is the password lcmd
//! knows, or an error, after which the request ends in a [`PasswordError`]. The
//! caller asks the user and tries again, as for every other archive.
//!
//! **Writing.** [`write`] passes the changes on; [`super::rewritable`] decides
//! whether what the plugin made replaces the archive.

mod listing;
mod source;
mod stream;
mod write;

use std::any::Any;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use lcmd_plugin_host::protocol::archive::{
    ArchiveType, CHECK, CheckParams, CheckReply, HEAD_BYTES, TAIL_BYTES,
};
use lcmd_plugin_host::{Call, PluginError, PluginHost, Problem};
use serde::Serialize;

use super::rewritable::{ArchiveRewriter, NeedsPassword};
use super::{
    ArchiveAccess, ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
    archive_traits, keys, property_descriptors,
};
use crate::i18n::Fill as _;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};
use crate::vfs::{CancelToken, VfsCaps};
use crate::{Password, VfsError};

pub(super) use source::is_plain;
use source::{LocalCopy, Served};
use stream::Pass;

/// The MIME type of a file from its lower-case name and its first bytes.
pub type MimeGuess = Arc<dyn Fn(&str, &[u8]) -> Option<String> + Send + Sync>;
/// The free bytes of the volume that holds a folder, when known.
pub type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// What the system adds to [`PluginArchives`].
#[derive(Clone, Default)]
pub struct PluginArchiveOptions {
    /// Without it the MIME types of plugins match nothing. Called on any thread;
    /// must be fast.
    pub mime_type: Option<MimeGuess>,
    /// Without it copies of archives are made without looking for room first.
    pub free_space: Option<FreeSpace>,
}

/// The archive types of the plugins of a [`PluginHost`].
pub struct PluginArchives {
    shared: Arc<Shared>,
}

struct Shared {
    host: Arc<PluginHost>,
    enabled: RwLock<BTreeSet<String>>,
    options: PluginArchiveOptions,
}

impl Shared {
    fn is_enabled(&self, id: &str) -> bool {
        self.enabled
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(id)
    }
}

impl PluginArchives {
    /// No plugin is turned on at first.
    pub fn new(host: Arc<PluginHost>, options: PluginArchiveOptions) -> Self {
        Self {
            shared: Arc::new(Shared {
                host,
                enabled: RwLock::default(),
                options,
            }),
        }
    }

    pub fn host(&self) -> &Arc<PluginHost> {
        &self.shared.host
    }

    /// Replaces the ids of the plugins the user has turned on. The others get no
    /// request from now on, whoever still holds their formats, and are stopped.
    /// Hand the new [`PluginArchives::formats`] to the registry afterwards.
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

    /// A format for every archive type of the plugins that are turned on and can
    /// run on this system, by id and then in the order of the manifest. Starts
    /// none of them. Ask again after [`PluginHost::rescan`].
    pub fn formats(&self) -> Vec<Arc<dyn ArchiveFormat>> {
        let language = self.shared.host.language();
        let mut formats: Vec<Arc<dyn ArchiveFormat>> = Vec::new();
        for found in self.shared.host.plugins() {
            let Ok(manifest) = &found.manifest else {
                continue;
            };
            if !self.shared.is_enabled(&found.id) || manifest.program().is_none() {
                continue;
            }
            for spec in manifest.archive_types() {
                formats.push(Arc::new(PluginFormat(Arc::new(Plugin {
                    shared: Arc::clone(&self.shared),
                    id: found.id.clone(),
                    name: found.name(language),
                    kind: FsKind::new(format!("archive/plugin/{}/{}", found.id, spec.name)),
                    label: spec.label_in(language).to_owned(),
                    spec,
                }))));
            }
        }
        formats
    }
}

/// One archive type of one plugin.
struct Plugin {
    shared: Arc<Shared>,
    id: String,
    /// To show.
    name: String,
    kind: FsKind,
    label: String,
    spec: ArchiveType,
}

impl Plugin {
    fn error(&self, problem: Problem) -> PluginError {
        PluginError {
            plugin: self.name.clone(),
            problem,
            output: String::new(),
        }
    }

    /// The error of an answer that breaks a rule of the archive methods.
    fn broken(&self, reason: &str) -> io::Error {
        io::Error::other(self.error(Problem::Protocol(reason.to_owned())))
    }

    /// The same for data that does not fit what the listing said, which is
    /// also what a wrong password looks like.
    fn damaged(&self, reason: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            self.error(Problem::Protocol(reason.to_owned())),
        )
    }

    /// Opens a request, if the plugin is (still) turned on.
    fn open(
        &self,
        method: &str,
        params: &impl Serialize,
        served: &Arc<Served>,
        cancel: &CancelToken,
    ) -> Result<Call, PluginError> {
        if !self.shared.is_enabled(&self.id) {
            return Err(self.error(Problem::Stopped));
        }
        let params = serde_json::to_value(params)
            .map_err(|error| self.error(Problem::Protocol(error.to_string())))?;
        self.shared
            .host
            .open(&self.id, method, params, served.callbacks(), cancel)
    }

    /// `archive.check`.
    fn accepts(&self, served: &Arc<Served>, cancel: &CancelToken) -> io::Result<bool> {
        let source = served.source();
        let size = source.size.unwrap_or(0);
        let head = served.read_at(0, HEAD_BYTES)?;
        let tail = served.read_at(size.saturating_sub(TAIL_BYTES as u64), TAIL_BYTES)?;
        let params = CheckParams {
            kind: self.spec.name.clone(),
            source,
            head: BASE64.encode(head),
            tail: BASE64.encode(tail),
        };
        let result = self
            .open(CHECK, &params, served, cancel)
            .and_then(Call::result)
            .map_err(|error| served.failure(self, error))?;
        serde_json::from_value::<CheckReply>(result)
            .map(|reply| reply.matches)
            .map_err(|_| self.broken("the result of archive.check has no \"match\""))
    }
}

/// What the index of an archive (or of a deferred folder) keeps for its format.
struct State {
    /// The copy the plugin reads, for one that needs a path the archive does not
    /// have. Deleted with the last index that uses it.
    copy: Option<Arc<LocalCopy>>,
    /// The ids of the deferred folders, by key.
    folders: Vec<String>,
    /// The password the listing needed: members and folders may need it too.
    password: Option<Password>,
    /// Reads of several members under way ([`ArchiveFormat::start_pass`]).
    passes: Mutex<Vec<Weak<Pass>>>,
}

fn state(state: Option<&(dyn Any + Send + Sync)>) -> Option<&State> {
    state?.downcast_ref()
}

/// Whether not all members are known.
fn has_deferred(kept: Option<&(dyn Any + Send + Sync)>) -> bool {
    state(kept).is_some_and(|state| !state.folders.is_empty())
}

struct PluginFormat(Arc<Plugin>);

impl PluginFormat {
    /// The archive as the plugin gets it. `copy`: made before, for this archive.
    fn serve(
        &self,
        input: ArchiveInput<'_>,
        name: String,
        copy: Option<Arc<LocalCopy>>,
        password: Option<Password>,
        config_cap: Option<u64>,
        cancel: &CancelToken,
    ) -> io::Result<Arc<Served>> {
        let path = input.local_path().and_then(Path::to_str).map(str::to_owned);
        let mut reader = input
            .into_reader()
            .ok_or_else(|| self.0.broken("no reader for the archive"))?;
        let mut copy = copy;
        let path = if !self.0.spec.local_path {
            None
        } else if let Some(copy) = &copy {
            Some(copy.path().to_owned())
        } else if path.is_some() {
            path
        } else {
            let made = LocalCopy::make(
                &mut reader,
                &name,
                self.0.spec.suffixes.first().map_or("", String::as_str),
                config_cap,
                self.0.shared.options.free_space.as_ref(),
                cancel,
            )?;
            let path = made.path().to_owned();
            copy = Some(Arc::new(made));
            Some(path)
        };
        Served::new(reader, name, path, copy, password)
    }

    /// Lists the archive or a deferred folder of it (`folder`, with the state of
    /// the index that holds it).
    fn list(
        &self,
        input: ArchiveInput<'_>,
        folder: Option<(&str, &State)>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let holder = folder.map(|(_, state)| state);
        let known = holder.and_then(|state| state.password.clone());
        let cancel = builder.cancel().clone();
        let served = self
            .serve(
                input,
                builder.container_name(),
                holder.and_then(|state| state.copy.clone()),
                known.clone().or_else(|| builder.password().cloned()),
                builder.config().entry_cap(),
                &cancel,
            )
            .map_err(|error| builder.parse_error(error))?;
        if folder.is_none() && self.0.spec.check {
            match self.0.accepts(&served, &cancel) {
                Ok(true) => {}
                Ok(false) => return Err(builder.decline()),
                Err(error) => return Err(index_error(builder, error)),
            }
        }
        let folders = listing::list(&self.0, &served, folder.map(|(id, _)| id), builder).map_err(
            |error| match error {
                listing::Error::Index(error) => error,
                listing::Error::Plugin(error) => index_error(builder, error),
            },
        )?;
        let password = if served.gave_password() {
            if known.is_none() {
                builder.mark_password_used();
            }
            known.or_else(|| builder.password().cloned())
        } else {
            known
        };
        builder.set_state(Arc::new(State {
            copy: served.copy(),
            folders,
            password,
            passes: Mutex::default(),
        }));
        Ok(())
    }
}

/// The error of a failed listing.
fn index_error(builder: &IndexBuilder<'_>, error: io::Error) -> VfsError {
    if !builder.cancel().is_cancelled() && NeedsPassword::of(&error).is_some() {
        return builder.password_error();
    }
    builder.parse_error(error)
}

impl ArchiveFormat for PluginFormat {
    fn kind(&self) -> FsKind {
        self.0.kind.clone()
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Owned(self.0.label.clone())
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Owned(&self.0.spec.suffixes)
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        let spec = &self.0.spec;
        self.0.shared.is_enabled(&self.0.id)
            && (spec.suffixes.iter().any(|suffix| probe.has_suffix(suffix))
                || spec
                    .signatures
                    .iter()
                    .any(|signature| signature.matches(probe.head, probe.tail))
                || (!spec.mime_types.is_empty()
                    && self
                        .0
                        .shared
                        .options
                        .mime_type
                        .as_ref()
                        .and_then(|guess| guess(probe.name, probe.head))
                        .is_some_and(|found| spec.mime_types.contains(&found))))
    }

    fn access(&self) -> ArchiveAccess {
        ArchiveAccess::ReaderAndPath
    }

    fn is_plugin(&self) -> bool {
        true
    }

    fn plugin_id(&self) -> Option<&str> {
        Some(&self.0.id)
    }

    fn blamed(&self, reason: String) -> String {
        // Translators: {reason} is a sentence from the plugin.
        crate::i18n::gettext("Plugin “{plugin}”: {reason}")
            .fill(&[("plugin", &self.0.name), ("reason", &reason)])
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        self.list(input, None, builder)
    }

    fn index_deferred(
        &self,
        input: ArchiveInput<'_>,
        key: u64,
        holder: Option<&(dyn Any + Send + Sync)>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let holder = state(holder).ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
            "the archive has no plugin state"
        )))?;
        let folder = usize::try_from(key)
            .ok()
            .and_then(|key| holder.folders.get(key))
            .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                "the archive has no plugin state"
            )))?;
        self.list(input, Some((folder, holder)), builder)
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        if member.size == 0 {
            return Ok(Box::new(io::empty()));
        }
        let missing = || self.0.broken("the member has no id");
        let id = member.raw_name.clone().ok_or_else(missing)?;
        let root = state(context.state).ok_or_else(missing)?;
        let listed = state(context.subtree_state)
            .and_then(|state| state.password.clone())
            .or_else(|| root.password.clone());
        // A password for a member that is not marked would be asked for again
        // and again, as lcmd only gives it to those that are.
        let may_ask = member.encrypted == Some(true) || listed.is_some();
        let password = context.password.cloned().or(listed);
        let served = self.serve(
            input,
            super::container_name(context.archive),
            root.copy.clone(),
            password.clone(),
            None,
            context.cancel,
        )?;
        let opened = if self.0.spec.ordered {
            let pass = root
                .passes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter_map(Weak::upgrade)
                .find(|pass| pass.serves(&id, context.cancel))
                .unwrap_or_else(|| {
                    Arc::new(Pass::new(
                        vec![(id.clone(), member.size)],
                        false,
                        context.cancel,
                    ))
                });
            stream::read_ordered(&self.0, &pass, &id, &served)
        } else {
            stream::read_one(&self.0, &id, member.size, &served, context.cancel)
        };
        match opened {
            Ok(reader) => Ok(Box::new(PasswordReader {
                reader,
                may_ask,
                archive: context.archive.clone(),
                plugin: Arc::clone(&self.0),
            })),
            Err(error) => Err(read_error(&self.0, may_ask, context.archive, error)),
        }
    }

    fn reads_in_order(&self) -> bool {
        self.0.spec.ordered
    }

    fn start_pass(
        &self,
        root: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        all: bool,
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        let files = files
            .iter()
            .map(|member| Some((member.raw_name.clone()?, member.size)))
            .collect::<Option<Vec<_>>>()?;
        let pass = Arc::new(Pass::new(files, all, cancel));
        let mut passes = state(root)?
            .passes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        passes.retain(|pass| pass.strong_count() > 0);
        passes.push(Arc::downgrade(&pass));
        Some(pass)
    }

    fn traits(&self) -> FsTraits {
        archive_traits(PermissionModel::Posix, Duration::from_secs(1))
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            keys::COMPRESSED_SIZE,
            keys::METHOD,
            keys::CRC32,
            keys::ENCRYPTED,
            keys::COMMENT,
            standard_keys::UNIX_MODE,
        ])
    }

    fn writable_at(&self, kept: Option<&(dyn Any + Send + Sync)>, _: &Path) -> bool {
        kept.is_some() && self.0.spec.writing.changes() && !has_deferred(kept)
    }

    fn write_refusal_at(
        &self,
        kept: Option<&(dyn Any + Send + Sync)>,
        _: &Path,
    ) -> Option<&'static str> {
        (self.0.spec.writing.changes() && has_deferred(kept)).then_some(crate::n_!(
            "Archives whose folders are listed on demand cannot be modified"
        ))
    }

    fn write_caps(&self) -> VfsCaps {
        write::caps(&self.0.spec.writing)
    }

    fn rewriter(&self) -> Option<&dyn ArchiveRewriter> {
        (!self.0.spec.writing.can.is_empty()).then_some(self)
    }

    fn encrypted_message(&self, _: Option<&(dyn Any + Send + Sync)>) -> Option<Cow<'static, str>> {
        None
    }
}

/// The error of a failed read of a member.
fn read_error(
    plugin: &Plugin,
    may_ask: bool,
    archive: &crate::Location,
    error: io::Error,
) -> io::Error {
    match NeedsPassword::of(&error) {
        None => error,
        Some(NeedsPassword { wrong }) if may_ask => crate::PasswordError {
            archive: archive.clone(),
            wrong,
        }
        .into_io(),
        Some(_) => plugin.broken("a password for a member that is not listed as encrypted"),
    }
}

/// The data of a member, with [`read_error`].
struct PasswordReader {
    reader: Box<dyn Read + Send>,
    may_ask: bool,
    archive: crate::Location,
    plugin: Arc<Plugin>,
}

impl Read for PasswordReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reader
            .read(buffer)
            .map_err(|error| read_error(&self.plugin, self.may_ask, &self.archive, error))
    }
}
