use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::jobs::{ConflictPolicy, JobCtx};
use crate::policy::FsOperation;
use crate::{EntryKind, Location, VfsError};

mod additions;
#[cfg(test)]
mod additions_tests;
#[cfg(all(test, unix))]
mod backslash_tests;
mod browsed;
#[cfg(test)]
mod changed_names_tests;
#[cfg(test)]
mod conflict_details_tests;
mod conflicts;
mod disc;
mod elevated;
#[cfg(all(test, unix))]
mod elevated_pack_tests;
mod fat_image;
mod folders;
#[cfg(test)]
mod limits_tests;
#[cfg(all(test, target_os = "linux"))]
mod utf8_name_tests;

use crate::code_page::CodePage;
mod detect;
mod external;
mod external_links;
#[cfg(all(test, unix))]
mod external_links_tests;
mod external_passes;
mod extract;
#[cfg(all(test, target_os = "linux"))]
mod fault_tests;
mod left_out;
#[cfg(test)]
mod left_out_tests;
mod limits;
#[cfg(test)]
mod links_tests;
mod made_folders;
mod names;
mod pack;
mod plugin_write;
pub(crate) mod private;
mod rewrite;
mod tar_copies;
#[cfg(test)]
mod tar_copies_tests;
mod tar_delete;
#[cfg(test)]
mod tar_delete_tests;
mod tar_extract;
#[cfg(test)]
mod tar_replace_tests;
#[cfg(test)]
mod tar_sparse_tests;
#[cfg(test)]
mod tar_streams_tests;
#[cfg(test)]
pub(super) mod tests;
#[cfg(test)]
pub(crate) use tests::undated_zip;
mod time;
mod unpack;
mod zip_extract;
pub(crate) use conflicts::fold_path;
use conflicts::{Conflicts, Decision, Folding};
use external::copy_cancellable;
#[cfg(all(test, unix))]
use extract::process_umask;
#[cfg(windows)]
use extract::set_metadata_times;
#[cfg(all(test, target_os = "linux"))]
use extract::set_user_xattrs;
pub(crate) use extract::symlink_target_safe;
use extract::{
    PendingLink, PlacedLinks, Restored, Times, extract_regular, extract_regular_at, make_symlink,
    set_metadata, user_xattr,
};
pub use folders::{folder_stem, unpack_folders};
#[cfg(windows)]
use limits::ratio_exceeded;
use limits::{COPY_BUFFER, Limits, MAX_ARCHIVE_ENTRIES};
use made_folders::Stored;
pub(crate) use names::safe_member as safe_member_name;
use names::{invalid, io_error, plain_member, selected_member, selected_path, shown_member};
use tar_copies::Earlier;
pub use time::set_local_utc_offset;

/// The code page ZIP member names without the UTF-8 flag are decoded with
/// (`archives.zip_name_encoding`), as the archive browser uses it.
fn zip_code_page(ctx: &JobCtx) -> CodePage {
    ctx.registry.archives().config().zip_code_page()
}

/// The policy precheck of an archive job: the archive jobs read and write native
/// paths, so the policy needs `LOCAL_PATH` besides the read/write capabilities.
fn allowed(
    ctx: &JobCtx,
    operation: FsOperation,
    sources: &[Location],
    target_folder: Option<&Path>,
) -> Result<(), VfsError> {
    let target = target_folder.map(Location::local);
    ctx.registry
        .check(operation, sources, target.as_ref())
        .map_err(VfsError::Denied)
}

/// `LZMA_PRESET_EXTREME`.
const XZ_PRESET_EXTREME: u32 = 1 << 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackFormat {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    SevenZip,
    Rar,
}

/// What to write; see `pack_spec` for the per-format meaning and validation.
#[derive(Clone, Debug)]
pub struct PackOptions {
    pub format: PackFormat,
    pub compression_level: u32,
    /// xz only: the "extreme" preset modifier.
    pub extreme: bool,
    pub encryption: super::pack_spec::Encryption,
    pub password: Option<super::pack_spec::Password>,
    /// 7z only: also encrypt the file list.
    pub encrypt_names: bool,
    /// 7z only.
    pub solid: bool,
    /// 7z only.
    pub multithread: bool,
    /// 7z only: split into volumes of this many bytes (`name.7z.001`, ...).
    pub volume_size: Option<u64>,
}

#[derive(Clone, Debug)]
struct SourceItem {
    path: PathBuf,
    name: String,
    kind: EntryKind,
    size: u64,
    mode: u32,
    modified: SystemTime,
}

#[derive(Clone, Debug)]
pub struct Pack {
    pub sources: Vec<Location>,
    pub output: PathBuf,
    pub options: PackOptions,
    /// The type of a plugin that writes the archive, instead of `options`.
    plugin: Option<PluginPack>,
    items: Vec<SourceItem>,
    /// What the user skipped while the sources were listed.
    left_out: Vec<crate::jobs::JobError>,
    /// In an elevated session: the staged copy of the sources (see [`elevated`]).
    staging: Option<std::sync::Arc<elevated::Staging>>,
}

impl Pack {
    pub fn new(sources: Vec<Location>, output: impl Into<PathBuf>, options: PackOptions) -> Self {
        Self {
            sources,
            output: output.into(),
            options,
            plugin: None,
            items: Vec::new(),
            left_out: Vec::new(),
            staging: None,
        }
    }

    /// Writes an archive type of a plugin.
    pub fn with_plugin(
        sources: Vec<Location>,
        output: impl Into<PathBuf>,
        plugin: PluginPack,
    ) -> Self {
        Self {
            plugin: Some(plugin),
            ..Self::new(sources, output, PackOptions::default())
        }
    }
}

/// How [`Pack::with_plugin`] writes.
#[derive(Clone, Debug)]
pub struct PluginPack {
    /// The type ([`crate::vfs::ArchiveVfs::creators`]).
    pub kind: crate::vfs::FsKind,
    pub level: Option<u32>,
    pub password: Option<super::pack_spec::Password>,
}

#[derive(Clone, Debug)]
pub struct Unpack {
    pub archive: PathBuf,
    pub target: PathBuf,
    pub selected: Option<Vec<PathBuf>>,
    pub conflict_policy: ConflictPolicy,
    /// `target` is the archive's own folder: not left behind empty.
    own_folder: bool,
    /// In an elevated session: the staged copy of the archive (see [`elevated`]).
    staging: Option<std::sync::Arc<elevated::Staging>>,
    /// This job unpacks a staged archive into the staging folder.
    in_staging: bool,
    /// The zip-bomb limits ([`Limits::DEFAULT`]; smaller in tests).
    limits: Limits,
    /// How the target tells names apart (as it does; tests on Linux emulate one
    /// that ignores case).
    folding: Folding,
    /// Shared with the other unpacks started with this one.
    batch: Option<crate::jobs::JobBatch>,
    /// What the job wrote for members without a time.
    undated: std::collections::HashSet<PathBuf>,
    /// The owners the archive records, when the copies are to get them.
    owners: std::collections::HashMap<PathBuf, crate::ops::owner::Owner>,
}

impl Unpack {
    pub fn new(archive: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        Self {
            archive: archive.into(),
            target: target.into(),
            selected: None,
            conflict_policy: ConflictPolicy::Ask,
            own_folder: false,
            staging: None,
            in_staging: false,
            limits: Limits::DEFAULT,
            folding: Folding::Real,
            batch: None,
            undated: std::collections::HashSet::new(),
            owners: std::collections::HashMap::new(),
        }
    }

    /// One of several unpacks started together: their "apply to all" answers
    /// hold for all of them.
    #[must_use]
    pub fn in_batch(mut self, batch: &crate::jobs::JobBatch) -> Self {
        self.batch = Some(batch.clone());
        self
    }

    /// The staged archive and the folder it is unpacked into, in `staging`.
    fn staged(&self, staging: &elevated::Staging) -> Result<Self, VfsError> {
        let name = self
            .archive
            .file_name()
            .ok_or_else(|| invalid(&self.archive, "the archive has no name"))?;
        let target = staging.folder("out")?;
        // The staging folder is empty: a conflict in it is one of two members.
        // Where it ignores case that must not lose one of them.
        let conflict_policy = if self.folding.folds(&target) {
            self.conflict_policy
        } else {
            ConflictPolicy::Overwrite
        };
        Ok(Self {
            archive: staging.folder("archive")?.join(name),
            target,
            selected: self.selected.clone(),
            conflict_policy,
            own_folder: false,
            staging: None,
            in_staging: true,
            limits: self.limits,
            folding: self.folding,
            batch: self.batch.clone(),
            undated: std::collections::HashSet::new(),
            owners: std::collections::HashMap::new(),
        })
    }

    /// The job with other zip-bomb limits (tests use a small ratio on small
    /// archives).
    #[cfg(test)]
    #[must_use]
    fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The job as on a target (and staging folder) that ignores case.
    #[cfg(test)]
    #[must_use]
    fn ignoring_case(mut self) -> Self {
        self.folding = Folding::Emulated;
        self
    }

    /// The target is a folder made for this archive ([`unpack_folders`]): when
    /// the unpack fails or is cancelled before anything is written, the job
    /// leaves no empty folder behind.
    #[must_use]
    pub fn into_own_folder(mut self) -> Self {
        self.own_folder = true;
        self
    }

    #[must_use]
    pub fn selected(mut self, paths: Vec<PathBuf>) -> Self {
        self.selected = Some(paths);
        self
    }

    #[must_use]
    pub fn with_conflict_policy(mut self, policy: ConflictPolicy) -> Self {
        self.conflict_policy = policy;
        self
    }
}

#[derive(Clone, Debug)]
pub struct TestArchive {
    pub archive: PathBuf,
}

impl TestArchive {
    pub fn new(archive: impl Into<PathBuf>) -> Self {
        Self {
            archive: archive.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AddToArchive {
    pub archive: PathBuf,
    pub sources: Vec<Location>,
    pub directory: PathBuf,
    /// What happens to a source whose name a member has.
    pub conflict_policy: ConflictPolicy,
    /// What `plan` decided.
    planned: Option<rewrite::PlannedAddition>,
}

impl AddToArchive {
    pub fn new(archive: impl Into<PathBuf>, sources: Vec<Location>, directory: PathBuf) -> Self {
        Self {
            archive: archive.into(),
            sources,
            directory,
            conflict_policy: ConflictPolicy::Ask,
            planned: None,
        }
    }

    #[must_use]
    pub fn with_conflict_policy(mut self, policy: ConflictPolicy) -> Self {
        self.conflict_policy = policy;
        self
    }
}

/// Deletes members of a ZIP or TAR archive, or of one that a plugin can change.
#[derive(Clone, Debug)]
pub struct DeleteFromZip {
    pub archive: PathBuf,
    pub members: Vec<PathBuf>,
    /// What `plan` found out about a TAR archive.
    planned: Option<rewrite::PlannedDeletion>,
}

impl DeleteFromZip {
    pub fn new(archive: impl Into<PathBuf>, members: Vec<PathBuf>) -> Self {
        Self {
            archive: archive.into(),
            members,
            planned: None,
        }
    }
}

pub fn archive_container(location: &Location) -> Option<(&Path, &Path)> {
    let Location::Archive { container, inner } = location else {
        return None;
    };
    match container.as_ref() {
        Location::Local(path) => Some((path, inner.0.as_path())),
        _ => None,
    }
}

/// True when `location` is inside a RAR archive, which can be read but never modified.
pub fn is_rar_location(location: &Location) -> bool {
    archive_root(location).is_some_and(crate::vfs::rar::is_rar_file)
}

pub fn archive_member_name(location: &Location) -> Option<PathBuf> {
    archive_container(location).map(|(_, member)| member.to_path_buf())
}

pub fn archive_root(location: &Location) -> Option<&Path> {
    archive_container(location).map(|(container, _)| container)
}
