//! Permissions, ownership, times and Windows attributes: what entries have, what a
//! multi-selection has in common, what the file system lets the user change, and the
//! job that changes it.
//!
//! - [`PermissionSet`]: one entry's permission metadata in its platform's model
//!   (Unix mode bits + owner + group, or Windows attribute bits).
//! - [`PermissionSummary`]: several entries combined, every bit and field either
//!   common to all of them or [`Tri::Mixed`]; the properties editor shows and edits
//!   a copy and turns the difference into a [`PermissionChange`]
//!   ([`PermissionSummary::change_to`]).
//! - [`editable`]: which parts the file system at a location allows changing, with the
//!   policy's reasons ([`crate::policy`]); [`accounts`] adds the user's privileges
//!   (owner changes need root or `CAP_CHOWN`, groups are limited to the user's own).
//! - [`ChangeAttributes`]: the job applying a change to locations, optionally to
//!   folder contents ([`Recursion`]), with separate changes for files and folders.
//! - [`mode`]: octal and symbolic (`rwxr-x---`) conversions.
//! - [`fs_properties`]: labelled file-system properties for display.
//!
//! **Not supported:** ACLs (POSIX ACLs, NTFS security descriptors) and extended
//! attributes are neither shown nor changed; Windows owners are not supported;
//! compression and encryption attributes are shown but cannot be changed (they need
//! other APIs than `SetFileAttributesW`). Changes are applied to native paths
//! (`Location::Local`) and, on backends with [`VfsCaps::CHANGE_ATTRIBUTES`] (the
//! built-in SFTP client), to permissions and modification times through the
//! [`Vfs`](crate::Vfs) (`remote.rs`).
//!
//! See "Permissions and attributes" in docs/ARCHITECTURE.md.

use std::time::SystemTime;

use crate::policy::{self, AttributeChange, Denial, FsOperation, OpContext};
use crate::property::{PropertyValue, keys};
use crate::vfs::archive::keys as archive_keys;
use crate::{Entry, EntryKind, FsInfo, PermissionModel, VfsCaps};

pub mod accounts;
mod apply;
mod change;
pub mod fs_properties;
pub mod mode;
mod remote;

#[cfg(unix)]
pub(crate) use apply::chmod_no_follow;
#[cfg(windows)]
pub(crate) use apply::open_entry_for_attributes;
pub(crate) use apply::set_file_modified;
pub(crate) use apply::set_modified_no_follow;
pub use apply::{AttributeFailure, Step as AttributeStep};
#[cfg(target_os = "linux")]
pub(crate) use apply::{Guard, set_modified_no_follow_at, set_open_entry};
pub use change::{
    BitChange, ChangeAttributes, NativeChange, PermissionChange, Recursion, apply_native,
    count_native,
};
#[cfg(target_os = "linux")]
pub(crate) use change::{apply_guarded, count_guarded};

/// Windows `FILE_ATTRIBUTE_*` bits.
pub mod win {
    pub use crate::property::win_attr::{
        ARCHIVE, COMPRESSED, DIRECTORY, ENCRYPTED, HIDDEN, READONLY, SYSTEM,
    };
    pub const TEMPORARY: u32 = 0x100;
    pub const OFFLINE: u32 = 0x1000;
    pub const NOT_CONTENT_INDEXED: u32 = 0x2000;
    /// The bits [`super::ChangeAttributes`] can change (`SetFileAttributesW`); others
    /// are kept.
    pub const SETTABLE: u32 =
        READONLY | HIDDEN | SYSTEM | ARCHIVE | TEMPORARY | OFFLINE | NOT_CONTENT_INDEXED;
}

/// One entry's Unix permission metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UnixPermissions {
    /// The permission bits ([`mode::PERMISSION_BITS`]), without the file type.
    pub mode: u32,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// One entry's permission metadata in the model of its file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionSet {
    Unix(UnixPermissions),
    /// `FILE_ATTRIBUTE_*` bits ([`win`]).
    Windows(u32),
    /// The entry or its file system has no permission metadata.
    None,
}

impl PermissionSet {
    /// The metadata of `entry` in `model` (the file system's
    /// [`FsTraits::permissions`](crate::FsTraits::permissions)).
    pub fn of(entry: &Entry, model: PermissionModel) -> Self {
        match model {
            PermissionModel::Posix => entry.attrs.unix_mode.map_or(Self::None, |mode| {
                Self::Unix(UnixPermissions {
                    mode: mode & mode::PERMISSION_BITS,
                    uid: entry.attrs.uid,
                    gid: entry.attrs.gid,
                })
            }),
            PermissionModel::WindowsAttributes => {
                let mut flags = entry.attrs.windows_flags;
                if entry.attrs.readonly {
                    flags |= win::READONLY;
                }
                Self::Windows(flags)
            }
            PermissionModel::None => Self::None,
        }
    }
}

/// A bit or a flag over several entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tri {
    Off,
    On,
    /// Set on some entries, not on others.
    Mixed,
}

/// Bits over several entries: each is on for all ([`BitSummary::on`]), off for all,
/// or mixed ([`BitSummary::mixed`]). `on & mixed` is always 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BitSummary {
    pub on: u32,
    pub mixed: u32,
}

impl BitSummary {
    /// The bits of one entry.
    pub const fn of(bits: u32) -> Self {
        Self { on: bits, mixed: 0 }
    }

    /// Adds another entry's bits.
    pub fn add(&mut self, bits: u32) {
        self.mixed |= self.on ^ bits;
        self.on &= bits & !self.mixed;
    }

    /// The state of the bits in `mask` (one bit, or several that are read together:
    /// mixed if they differ).
    pub fn get(&self, mask: u32) -> Tri {
        if self.mixed & mask != 0 {
            Tri::Mixed
        } else if self.on & mask == mask {
            Tri::On
        } else if self.on & mask == 0 {
            Tri::Off
        } else {
            Tri::Mixed
        }
    }

    pub fn set(&mut self, mask: u32, state: Tri) {
        match state {
            Tri::On => {
                self.on |= mask;
                self.mixed &= !mask;
            }
            Tri::Off => {
                self.on &= !mask;
                self.mixed &= !mask;
            }
            Tri::Mixed => {
                self.on &= !mask;
                self.mixed |= mask;
            }
        }
    }

    /// The change from `self` to `edited`, limited to `relevant` bits: bits edited to
    /// on or off where they were not already so on every entry; mixed bits are kept
    /// (a bit can only become mixed by staying as it was).
    pub fn change_to(&self, edited: &Self, relevant: u32) -> BitChange {
        let all_off = !self.on & !self.mixed;
        let edited_off = !edited.on & !edited.mixed;
        BitChange {
            set: edited.on & !self.on & relevant,
            clear: edited_off & !all_off & relevant,
        }
    }
}

/// A value over several entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Common<T> {
    /// No entry has the value (or there are no entries).
    #[default]
    Unknown,
    /// All entries have this value.
    Same(T),
    /// The entries differ (or only some have a value).
    Mixed,
}

impl<T: PartialEq> Common<T> {
    fn add(&mut self, first: bool, value: Option<T>) {
        *self = match (first, std::mem::replace(self, Self::Unknown), value) {
            (true, _, Some(value)) => Self::Same(value),
            (true, _, None) | (false, Self::Unknown, None) => Self::Unknown,
            (false, Self::Same(current), Some(value)) if current == value => Self::Same(current),
            (false, ..) => Self::Mixed,
        };
    }

    pub fn same(&self) -> Option<&T> {
        match self {
            Self::Same(value) => Some(value),
            Self::Unknown | Self::Mixed => None,
        }
    }
}

/// The permission metadata of several entries, for display and editing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionSummary {
    /// Regular files and special files.
    pub files: usize,
    pub folders: usize,
    pub symlinks: usize,
    /// Unix permission bits of the entries that are not symbolic links (links have no
    /// permissions of their own); `None` without such entries or in another model.
    pub mode: Option<BitSummary>,
    pub owner: Common<u32>,
    pub group: Common<u32>,
    /// Windows attribute bits; `None` outside [`PermissionModel::WindowsAttributes`].
    pub attributes: Option<BitSummary>,
    pub modified: Common<SystemTime>,
    pub accessed: Common<SystemTime>,
}

impl PermissionSummary {
    /// Combines `entries` in `model` (the file system's permission model).
    pub fn of(entries: &[Entry], model: PermissionModel) -> Self {
        let mut summary = Self::default();
        let mut mode: Option<BitSummary> = None;
        let mut attributes: Option<BitSummary> = None;
        for (index, entry) in entries.iter().enumerate() {
            let first = index == 0;
            match entry.kind {
                EntryKind::Dir => summary.folders += 1,
                EntryKind::Symlink { .. } => summary.symlinks += 1,
                EntryKind::File | EntryKind::Special => summary.files += 1,
            }
            match PermissionSet::of(entry, model) {
                PermissionSet::Unix(unix) if !entry.is_link() => match &mut mode {
                    Some(bits) => bits.add(unix.mode),
                    None => mode = Some(BitSummary::of(unix.mode)),
                },
                PermissionSet::Windows(flags) => match &mut attributes {
                    Some(bits) => bits.add(flags),
                    None => attributes = Some(BitSummary::of(flags)),
                },
                PermissionSet::Unix(_) | PermissionSet::None => {}
            }
            summary.owner.add(first, entry.attrs.uid);
            summary.group.add(first, entry.attrs.gid);
            summary.modified.add(first, entry.modified);
            summary.accessed.add(
                first,
                entry
                    .property(keys::ACCESSED)
                    .and_then(|value| value.as_time()),
            );
        }
        summary.mode = mode;
        summary.attributes = attributes;
        summary
    }

    pub fn len(&self) -> usize {
        self.files + self.folders + self.symlinks
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The change that turns `self` into `edited` (a copy the editor changed): bits
    /// set or cleared where they differ, the owner, group and times where `edited`
    /// has a value different from `self` (a value that is still [`Common::Mixed`]
    /// or [`Common::Unknown`] is kept).
    pub fn change_to(&self, edited: &Self) -> PermissionChange {
        fn changed<T: Copy + PartialEq>(original: &Common<T>, edited: &Common<T>) -> Option<T> {
            match edited {
                Common::Same(value) if original.same() != Some(value) => Some(*value),
                _ => None,
            }
        }
        let bits = |original: Option<BitSummary>, edited: Option<BitSummary>, relevant| match (
            original, edited,
        ) {
            (Some(original), Some(edited)) => original.change_to(&edited, relevant),
            _ => BitChange::NONE,
        };
        PermissionChange {
            mode: bits(self.mode, edited.mode, mode::PERMISSION_BITS),
            attributes: bits(self.attributes, edited.attributes, win::SETTABLE),
            owner: changed(&self.owner, &edited.owner),
            group: changed(&self.group, &edited.group),
            modified: changed(&self.modified, &edited.modified),
            accessed: changed(&self.accessed, &edited.accessed),
        }
    }
}

/// The Unix permissions that entries only report as properties, never as
/// attributes to apply to copies: members of archives and files in disk images
/// (`unix.mode`, `unix.uid`, `unix.gid`, `archive.user`, `archive.group`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportedPermissions {
    /// The permission bits of the entries that are not symbolic links.
    pub mode: Option<BitSummary>,
    /// "name (id)", or what is known of them, as stored: never looked up among
    /// the accounts of this computer.
    pub owner: Common<String>,
    pub group: Common<String>,
}

impl ReportedPermissions {
    /// Combines `entries`.
    pub fn of(entries: &[Entry]) -> Self {
        let mut reported = Self::default();
        let mut missing = false;
        for (index, entry) in entries.iter().enumerate() {
            let first = index == 0;
            if !entry.is_link() {
                match (entry.property(keys::UNIX_MODE), &mut reported.mode) {
                    (Some(PropertyValue::Mode(mode)), Some(bits)) => bits.add(mode),
                    (Some(PropertyValue::Mode(mode)), none) => *none = Some(BitSummary::of(mode)),
                    _ => missing = true,
                }
            }
            let account = |id: &str, name: &str| {
                let id = match entry.property(id) {
                    Some(PropertyValue::UInt(id)) => Some(id.to_string()),
                    _ => None,
                };
                let name = match entry.property(name) {
                    Some(PropertyValue::Text(name)) if !name.is_empty() => Some(name),
                    _ => None,
                };
                match (name, id) {
                    (Some(name), Some(id)) => Some(format!("{name} ({id})")),
                    (Some(name), None) => Some(name.to_string()),
                    (None, id) => id,
                }
            };
            reported
                .owner
                .add(first, account(keys::UNIX_UID, archive_keys::USER));
            reported
                .group
                .add(first, account(keys::UNIX_GID, archive_keys::GROUP));
        }
        // Some entries do not say: nothing is common to all of them.
        if missing && let Some(bits) = &mut reported.mode {
            *bits = BitSummary {
                on: 0,
                mixed: mode::PERMISSION_BITS,
            };
        }
        reported
    }

    /// Whether the entries report nothing.
    pub fn is_empty(&self) -> bool {
        self.mode.is_none() && self.owner == Common::Unknown && self.group == Common::Unknown
    }
}

/// Which permission metadata the file system at a location has and which parts the
/// user may change there, decided by the policy from its [`FsInfo`] (pure, no I/O).
///
/// Privileges are separate: an allowed `ownership` means the file system stores
/// owners; whether this user may change them is [`accounts::can_change_owner`] and
/// [`accounts::assignable_groups`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditableAttributes {
    /// What to show: Unix permissions, Windows attributes or nothing.
    pub model: PermissionModel,
    /// Unix permission bits ([`AttributeChange::Permissions`]).
    pub permissions: Result<(), Denial>,
    /// Owner and group ([`AttributeChange::Ownership`]).
    pub ownership: Result<(), Denial>,
    /// Modification and access times ([`AttributeChange::Times`]).
    pub times: Result<(), Denial>,
    /// Windows attribute bits ([`AttributeChange::WindowsAttributes`]).
    pub windows_attributes: Result<(), Denial>,
}

impl EditableAttributes {
    /// Whether anything can be changed.
    pub fn any(&self) -> bool {
        self.permissions.is_ok()
            || self.ownership.is_ok()
            || self.times.is_ok()
            || self.windows_attributes.is_ok()
    }

    pub fn get(&self, change: AttributeChange) -> &Result<(), Denial> {
        match change {
            AttributeChange::Permissions => &self.permissions,
            AttributeChange::Ownership => &self.ownership,
            AttributeChange::Times => &self.times,
            AttributeChange::WindowsAttributes => &self.windows_attributes,
        }
    }
}

/// What can be changed at the location `info` describes: the policy's
/// [`FsOperation::SetAttributes`] checks, plus the model (Unix permissions and owners
/// only on file systems with Unix permissions; Windows attributes only on ones that
/// keep them). Changes are applied to native paths or by a backend that says so,
/// so locations with neither [`VfsCaps::LOCAL_PATH`] nor
/// [`VfsCaps::CHANGE_ATTRIBUTES`] allow nothing.
pub fn editable(info: &FsInfo) -> EditableAttributes {
    let model = info.traits.permissions;
    let check = |change: AttributeChange| -> Result<(), Denial> {
        policy::check(
            FsOperation::SetAttributes(change),
            &OpContext::new().source(info),
        )?;
        let model_has = match change {
            AttributeChange::Permissions | AttributeChange::Ownership => {
                model == PermissionModel::Posix
            }
            AttributeChange::WindowsAttributes => model == PermissionModel::WindowsAttributes,
            AttributeChange::Times => true,
        };
        if !model_has {
            return Err(policy::missing_capability(capability(change), info));
        }
        if !info.allows(VfsCaps::LOCAL_PATH) && !info.allows(VfsCaps::CHANGE_ATTRIBUTES) {
            return Err(policy::missing_capability(VfsCaps::LOCAL_PATH, info));
        }
        Ok(())
    };
    EditableAttributes {
        model,
        permissions: check(AttributeChange::Permissions),
        ownership: check(AttributeChange::Ownership),
        times: check(AttributeChange::Times),
        windows_attributes: check(AttributeChange::WindowsAttributes),
    }
}

const fn capability(change: AttributeChange) -> VfsCaps {
    match change {
        AttributeChange::Permissions => VfsCaps::PERMISSIONS,
        AttributeChange::Ownership => VfsCaps::OWNERSHIP,
        AttributeChange::Times => VfsCaps::SET_TIMES,
        AttributeChange::WindowsAttributes => VfsCaps::SET_ATTRIBUTES,
    }
}

#[cfg(test)]
mod tests;
