//! What a copied or moved folder keeps of its source: its permission bits (on
//! Windows its attributes) and its modification time, each as the copy
//! options say.
//!
//! A folder gets them when it is complete: writing into it changes its time,
//! and a read-only one takes nothing. Until then it has the permissions of
//! its source, and its owner may write into it; so it is never open to anyone
//! the source is closed to, also when the job is cancelled half way. Only
//! folders the job makes are changed, never one that was there.
//!
//! The exceptions are those of files: a source without Unix permissions says
//! nothing about them, and what the target cannot store is left out. (An
//! archive counts as such a source: copying out of one never applies its
//! permissions.) A target that refuses them is an error of the folder. The
//! folder stays, with all that is in it, and the job reports it. Only the time
//! is left out silently where a server or plugin refuses it: many set the
//! times of files but not of folders.

use std::fs;
use std::time::SystemTime;

use super::CopyOptions;
use super::owner::{self, Made, Owner};
use super::transfer::{keep_mode, keep_modified};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::JobCtx;
use crate::{Entry, EntryKind, Location, Vfs, VfsCaps, VfsError};

/// The attributes one new folder gets.
#[derive(Clone, Debug, Default)]
pub(crate) struct FolderAttributes {
    mode: Option<u32>,
    modified: Option<SystemTime>,
    #[cfg(windows)]
    windows: Option<fs::Permissions>,
    /// The folder it is a copy of, and the owner known of that.
    source: Option<(Location, Option<Owner>)>,
}

impl FolderAttributes {
    /// Of a folder that is to get the permission bits `mode`, whatever its
    /// source says.
    pub(crate) fn with_mode(mode: u32) -> Self {
        Self {
            mode: Some(mode & 0o7777),
            ..Self::default()
        }
    }

    /// What a copy of the folder `src` keeps under `options`; `entry` is what
    /// its backend says about it. Of a link that is followed on a server only
    /// the attributes of the link itself are known: none are kept.
    pub(crate) fn of(src: &Location, entry: &Entry, options: &CopyOptions) -> Self {
        if entry.kind != EntryKind::Dir {
            return Self::default();
        }
        Self {
            mode: entry
                .attrs
                .unix_mode
                .filter(|_| options.preserve_permissions)
                .map(|mode| mode & 0o7777)
                .map(|mode| {
                    if options.without_read_only {
                        mode | 0o200
                    } else {
                        mode
                    }
                }),
            modified: entry.modified.filter(|_| options.preserve_times),
            #[cfg(windows)]
            windows: windows_attributes(src, options),
            source: Some((src.clone(), owner::recorded(src, entry))),
        }
    }

    /// What a new folder keeps of the folder `source`, which may be a link that is
    /// followed; nothing when it cannot be told.
    pub(crate) fn of_source(ctx: &JobCtx, source: &Location, options: &CopyOptions) -> Self {
        let of = |source: &Location| {
            let entry = ctx.registry.resolve(source).stat(source).ok()?;
            if let (true, Location::Local(path)) = (entry.is_link(), source) {
                let folder = Location::Local(fs::canonicalize(path).ok()?);
                let entry = ctx.registry.resolve(&folder).stat(&folder).ok()?;
                return Some(Self::of(&folder, &entry, options));
            }
            Some(Self::of(source, &entry, options))
        };
        of(source).unwrap_or_default()
    }

    /// Makes the folder `dst` on `vfs`, to be [finished](Self::finish) when it
    /// is filled. `false`: a folder was there by now, which keeps its own.
    pub(crate) fn create(&self, vfs: &dyn Vfs, dst: &Location) -> Result<bool, VfsError> {
        let mode = self.mode.map(|mode| mode & 0o1777 | 0o700);
        match vfs.create_new_dir(dst, mode) {
            Ok(()) => Ok(true),
            Err(VfsError::Unsupported) => {
                vfs.create_dir(dst)?;
                if let Some(mode) = mode {
                    // A target that refuses is asked again at the end.
                    let _ = set(vfs, dst, Some(mode), None);
                }
                Ok(true)
            }
            Err(error)
                if error.is_already_exists() && vfs.stat(dst).is_ok_and(|entry| entry.is_dir()) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// [`Self::finish`], and in administrator mode the folder's owner.
    pub(crate) fn finish_in(
        &self,
        ctx: &JobCtx,
        vfs: &dyn Vfs,
        dst: &Location,
    ) -> Result<(), VfsError> {
        let Some(owners) = ctx.owners_at(dst) else {
            return self.finish(vfs, dst);
        };
        if self.modified.is_some() {
            set(vfs, dst, None, self.modified)?;
        }
        owners.settle(ctx, dst, &self.to_give(self.mode_for(dst)))
    }

    /// Gives the filled folder `dst`, which [`Self::create`] made, its
    /// attributes. A link that took its place meanwhile is never followed.
    pub(crate) fn finish(&self, vfs: &dyn Vfs, dst: &Location) -> Result<(), VfsError> {
        #[cfg(windows)]
        if let (Some(permissions), Location::Local(path), true) =
            (&self.windows, dst, vfs.native_paths())
        {
            return self
                .finish_native(path, permissions)
                .map_err(|error| VfsError::from_io(dst, error));
        }
        let mode = self.mode_for(dst);
        if mode.is_none() && self.modified.is_none() {
            return Ok(());
        }
        if let (Location::Local(path), true) = (dst, vfs.native_paths())
            && !fs::symlink_metadata(path)
                .map_err(|error| VfsError::from_io(dst, error))?
                .is_dir()
        {
            return Err(replaced(dst));
        }
        set(vfs, dst, mode, self.modified)
    }

    /// The permission bits that `dst` is to get, where it has any.
    fn mode_for(&self, dst: &Location) -> Option<u32> {
        // Local folders of Windows have no permission bits.
        let mode = self
            .mode
            .filter(|_| cfg!(unix) || !matches!(dst, Location::Local(_)));
        #[cfg(unix)]
        let mode = match dst {
            // One without permissions has none to give, and may refuse them.
            Location::Local(path) if !crate::LocalVfs::keeps_unix_modes(path) => None,
            Location::Local(path) => mode.map(|mode| super::transfer::settable(path, mode)),
            _ => mode,
        };
        mode
    }

    /// Gives the folder `dst` that is left half filled to its owner, who could
    /// not look at it or remove it otherwise.
    pub(crate) fn hand_over(&self, ctx: &JobCtx, dst: &Location) {
        if let Some(owners) = ctx.owners_at(dst) {
            // The job ends as cancelled whatever comes of it.
            let _ = owners.settle(ctx, dst, &self.to_give(None));
        }
    }

    fn to_give(&self, mode: Option<u32>) -> Made<'_> {
        Made {
            src: self.source.as_ref().map(|(source, _)| source),
            recorded: self.source.as_ref().and_then(|(_, owner)| *owner),
            by_helper: false,
            mode,
        }
    }

    /// The attributes last: they may make the folder read-only.
    #[cfg(windows)]
    fn finish_native(
        &self,
        path: &std::path::Path,
        permissions: &fs::Permissions,
    ) -> std::io::Result<()> {
        let folder = crate::perms::open_entry_for_attributes(path)?;
        if let Some(modified) = self.modified {
            crate::perms::set_file_modified(&folder, modified)?;
        }
        folder.set_permissions(permissions.clone())
    }
}

/// The attributes of the local folder `src` when `options` keep them.
#[cfg(windows)]
fn windows_attributes(src: &Location, options: &CopyOptions) -> Option<fs::Permissions> {
    let (true, Location::Local(path)) = (options.preserve_permissions, src) else {
        return None;
    };
    let mut permissions = fs::symlink_metadata(path).ok()?.permissions();
    if options.without_read_only {
        // Windows only: no Unix mode is opened up.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
    }
    Some(permissions)
}

/// Sets what is given on the folder `dst` itself, leaving out what `vfs`
/// cannot set.
fn set(
    vfs: &dyn Vfs,
    dst: &Location,
    mode: Option<u32>,
    modified: Option<SystemTime>,
) -> Result<(), VfsError> {
    match vfs.set_entry_attributes(dst, mode, modified) {
        Ok(()) => return Ok(()),
        // Both or neither for a local folder.
        Err(VfsError::Unsupported) if matches!(dst, Location::Local(_)) => return Ok(()),
        Err(error) if matches!(dst, Location::Local(_)) => return Err(error),
        Err(VfsError::Unsupported) if !vfs.capabilities().contains(VfsCaps::CHANGE_ATTRIBUTES) => {}
        // One of the two may still work. These follow a link.
        Err(_) => {
            if !vfs.stat(dst)?.is_dir() {
                return Err(replaced(dst));
            }
        }
    }
    let keep_all = CopyOptions {
        preserve_permissions: true,
        preserve_times: true,
        ..CopyOptions::default()
    };
    let permissions = keep_mode(vfs, dst, mode, &keep_all);
    // Many servers and plugins set the times of files only: that is no reason
    // to call every copy to them incomplete, nor to keep a moved source.
    let _ = keep_modified(vfs, dst, modified, &keep_all);
    permissions
}

fn replaced(dst: &Location) -> VfsError {
    VfsError::from_io(
        dst,
        std::io::Error::other(gettext("something else took the place of the new folder")),
    )
}

/// What a job reports about a folder that [`FolderAttributes::finish`] failed
/// for.
pub(crate) fn not_kept(error: &VfsError) -> FailureText {
    FailureText::of(error).map(|error| {
        // Translators: a new folder was copied with everything in it, but the
        // system refused to give it the permissions or the modification time of
        // the original; {error} is the reason.
        gettext("the folder was copied, but without its permissions or time: {error}")
            .fill(&[("error", &error)])
    })
}
