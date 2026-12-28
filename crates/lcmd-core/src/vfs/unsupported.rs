//! The backend for locations no file system handles.

use std::borrow::Cow;
use std::io::Write;

use crate::VfsError;
use crate::entry::Entry;
use crate::i18n::{Fill, gettext};
use crate::location::Location;
use crate::vfs::{
    CancelToken, FsInfo, FsKind, FsTraits, NameRules, PermissionModel, ReadOnlyReason, ReadSeek,
    Vfs, VfsCaps, WriteOpts, uri_scheme,
};

/// What [`crate::VfsRegistry::resolve`] returns for a location no backend handles: a
/// `Remote` URI with an unknown scheme or a `Virtual` id nothing is registered for.
///
/// Every operation fails with [`VfsError::Unsupported`], so such a location can never
/// reach another backend (in particular never the local file system). Its [`FsInfo`]
/// has the kind [`FsKind::UNSUPPORTED`], no capabilities and a user-facing label that
/// says why ([`UnsupportedVfs::reason`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct UnsupportedVfs;

impl UnsupportedVfs {
    /// A sentence explaining why `location` cannot be opened, naming the URI scheme.
    pub fn reason(location: &Location) -> Cow<'static, str> {
        match location {
            Location::Remote { uri } => match uri_scheme(uri) {
                // Translators: {scheme} is a URI scheme such as "sftp".
                Some(scheme) => Cow::Owned(
                    gettext("“{scheme}:” locations are not supported").fill(&[("scheme", &scheme)]),
                ),
                None => Cow::Owned(gettext("This address has no supported scheme")),
            },
            Location::Virtual { .. } => {
                Cow::Owned(gettext("This virtual folder is no longer available"))
            }
            Location::Local(_) | Location::Archive { .. } => {
                Cow::Owned(gettext("This location is not supported"))
            }
        }
    }
}

/// A user-facing message for `error` from `vfs` at `location`: for a location no
/// backend handles (the [`UnsupportedVfs`]) the reason naming the scheme, otherwise the
/// error itself.
pub fn error_message(vfs: &dyn Vfs, location: &Location, error: &VfsError) -> String {
    if matches!(error, VfsError::Unsupported) {
        let info = vfs.info(location);
        if info.kind == FsKind::UNSUPPORTED {
            return info.label.into_owned();
        }
    }
    error.to_string()
}

impl Vfs for UnsupportedVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::empty()
    }

    fn info(&self, location: &Location) -> FsInfo {
        FsInfo {
            kind: FsKind::UNSUPPORTED,
            label: Self::reason(location),
            caps: VfsCaps::empty(),
            traits: FsTraits {
                names: NameRules::permissive(),
                permissions: PermissionModel::None,
                ..FsTraits::posix()
            },
            properties: crate::property::no_descriptors(),
            read_only: Some(ReadOnlyReason::Backend),
        }
    }

    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn stat(&self, _location: &Location) -> Result<Entry, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn open_read(&self, _location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operation_is_unsupported_and_info_names_the_scheme() {
        let location = Location::Remote {
            uri: "Foo:///etc/passwd".into(),
        };
        let vfs = UnsupportedVfs;
        assert!(matches!(vfs.stat(&location), Err(VfsError::Unsupported)));
        assert!(matches!(
            vfs.open_read(&location),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.read_dir(&location, &CancelToken::default(), &mut |_| {}),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.open_write(&location, WriteOpts),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.create_dir(&location),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.remove(&location, true),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.rename(&location, &location),
            Err(VfsError::Unsupported)
        ));
        let info = vfs.info(&location);
        assert_eq!(info.kind, FsKind::UNSUPPORTED);
        assert!(info.caps.is_empty());
        assert!(info.is_read_only());
        assert!(info.label.contains("“foo:”"), "{}", info.label);
        assert_eq!(
            error_message(&vfs, &location, &VfsError::Unsupported),
            "“foo:” locations are not supported"
        );
        assert_eq!(
            error_message(&vfs, &location, &VfsError::Cancelled),
            VfsError::Cancelled.to_string()
        );
        assert_eq!(
            error_message(&crate::LocalVfs, &location, &VfsError::Unsupported),
            VfsError::Unsupported.to_string()
        );
        assert!(
            vfs.info(&Location::Virtual { id: "gone".into() })
                .label
                .contains("virtual folder")
        );
    }
}
