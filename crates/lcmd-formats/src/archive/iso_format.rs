//! ISO 9660 disc images (with Joliet and Rock Ridge), read by the parser in
//! [`super::iso`].
use std::borrow::Cow;
use std::io::{self, Read, Seek};
use std::sync::Arc;
use std::time::Duration;

use crate::VfsError;
use crate::n_;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};

use super::iso::{self, DiscKind, Extent, ExtentReader, IsoEntryKind, IsoError, Limits};
use super::{
    ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Owner, Probe, Suffixes,
    archive_traits, keys, property_descriptors,
};

/// Set in [`Member::offset`] of a multi-extent file: the low bits index
/// [`IsoState::extents`]. Byte offsets in an image never reach it.
const MULTI_EXTENT: u64 = 1 << 63;
/// [`Member::method`] of zisofs-compressed files, which cannot be read.
const ZISOFS: &str = "zisofs";

/// The extents of the multi-extent files of one image.
pub(super) struct IsoState {
    extents: Vec<Vec<Extent>>,
}

/// ISO 9660 disc images (`archive/iso`), recognised by the `CD001` volume
/// descriptor at sector 16 whatever the name (hybrid images that boot from USB
/// sticks and `.img` files included), and by the `.iso` name when nothing else
/// matches (so that a damaged `.iso` reports why it cannot be read). Read-only.
///
/// Names come from Rock Ridge, else Joliet, else the plain ISO 9660 names (see
/// [`super::iso`]). Rock Ridge permissions and owners are reported as `unix.mode`,
/// `unix.uid` and `unix.gid` (never applied when copying out), Rock Ridge
/// symbolic links are listed as links (never followed), and device files are left
/// out. The volume label is kept with the index ([`super::ArchiveVfs::volume_label`]).
///
/// Members are stored, not compressed: each one's extents are checked to lie
/// inside the image, and the size limits are those of
/// [`IndexBuilder::add_stored`]. zisofs-compressed files are listed but cannot be
/// read.
#[derive(Clone, Copy, Debug, Default)]
pub struct IsoFormat;

/// Why a scan stopped: the parser, or the index refusing a member.
enum Failure {
    Iso(IsoError),
    Index(VfsError),
}

impl From<IsoError> for Failure {
    fn from(error: IsoError) -> Self {
        Self::Iso(error)
    }
}

impl ArchiveFormat for IsoFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/iso")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("ISO disc image"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".iso"])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        match probe.disc {
            Some(DiscKind::Iso9660) => true,
            Some(DiscKind::Udf) => false,
            None => probe.has_suffix(".iso"),
        }
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut reader = input
            .into_reader()
            .ok_or_else(|| builder.invalid(crate::n_!("disc images are read through a reader")))?;
        let size = builder.archive_size();
        let (state, label) = index_volume(builder, &mut reader, size, "")?;
        if let Some(label) = &label {
            builder.set_label(label);
        }
        builder.set_state(Arc::new(state));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let reader = input
            .into_reader()
            .ok_or_else(|| io::Error::other("disc images are read through a reader"))?;
        let state = context
            .state
            .and_then(|state| state.downcast_ref::<IsoState>());
        open_volume_member(reader, member, state)
    }

    fn traits(&self) -> FsTraits {
        let mut traits = archive_traits(PermissionModel::Posix, Duration::from_secs(1));
        traits.names.forbid_control_chars = true;
        traits
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            keys::METHOD,
            standard_keys::UNIX_MODE,
            standard_keys::UNIX_UID,
            standard_keys::UNIX_GID,
        ])
    }
}

/// Adds the files of the ISO 9660 volume in `reader` (`size` bytes) to `builder`,
/// under the folder `prefix` (empty for the root). Returns what reading the
/// members needs ([`open_volume_member`]) and the volume label. Shared with the
/// data tracks of CD images ([`super::CueFormat`]).
pub(super) fn index_volume<R: Read + Seek + ?Sized>(
    builder: &mut IndexBuilder<'_>,
    reader: &mut R,
    size: u64,
    prefix: &str,
) -> Result<(IsoState, Option<String>), VfsError> {
    let limits = Limits {
        // Every directory also has its `.` and `..` records.
        max_records: builder
            .config()
            .max_entries
            .saturating_mul(3)
            .saturating_add(16),
        max_depth: iso::MAX_DEPTH,
    };
    let cancel = builder.cancel().clone();
    let mut multi = Vec::new();
    let result = iso::scan(reader, size, limits, &cancel, &mut |entry| {
        let owner = Owner {
            uid: entry.uid.map(u64::from),
            gid: entry.gid.map(u64::from),
            ..Owner::default()
        };
        let owner = builder.owner(owner);
        let member = match entry.kind {
            IsoEntryKind::Dir => Member {
                modified: entry.modified,
                mode: entry.mode,
                owner,
                ..Member::directory()
            },
            IsoEntryKind::Symlink(target) => Member {
                modified: entry.modified,
                mode: entry.mode,
                owner,
                link_target: Some(Arc::from(target)),
                ..Member::file(0)
            },
            IsoEntryKind::File(extents) => {
                let offset = if let [single] = extents.as_slice() {
                    single.start
                } else {
                    multi.push(extents);
                    MULTI_EXTENT | (multi.len() as u64 - 1)
                };
                Member {
                    modified: entry.modified,
                    mode: entry.mode,
                    owner,
                    offset,
                    method: entry.zisofs.then(|| builder.intern(ZISOFS)),
                    ..Member::file(entry.size)
                }
            }
        };
        let path = if prefix.is_empty() {
            Cow::Borrowed(entry.path.as_str())
        } else {
            Cow::Owned(format!("{prefix}/{}", entry.path))
        };
        builder
            .add_stored(path.as_bytes(), member)
            .map_err(Failure::Index)
    });
    let volume = result.map_err(|failure| match failure {
        Failure::Index(error) => error,
        Failure::Iso(IsoError::Cancelled) => VfsError::Cancelled,
        Failure::Iso(IsoError::Io(error)) => builder.read_error(error),
        Failure::Iso(IsoError::Invalid(reason)) => builder.invalid(reason),
    })?;
    Ok((IsoState { extents: multi }, volume.label))
}

/// A stream of the ISO 9660 `member` of the volume in `reader`, indexed by
/// [`index_volume`] (which returned `state`).
pub(super) fn open_volume_member<R: Read + Seek + Send + 'static>(
    reader: R,
    member: &Member,
    state: Option<&IsoState>,
) -> io::Result<Box<dyn Read + Send>> {
    if member.method.as_deref() == Some(ZISOFS) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            crate::i18n::gettext("zisofs-compressed files in disc images are not supported"),
        ));
    }
    let extents = if member.offset & MULTI_EXTENT == 0 {
        vec![Extent {
            start: member.offset,
            len: member.size,
        }]
    } else {
        let index = usize::try_from(member.offset & !MULTI_EXTENT).unwrap_or(usize::MAX);
        state
            .and_then(|state| state.extents.get(index))
            .cloned()
            .ok_or_else(|| io::Error::other("disc image index is missing extents"))?
    };
    Ok(Box::new(ExtentReader::new(reader, extents)))
}
