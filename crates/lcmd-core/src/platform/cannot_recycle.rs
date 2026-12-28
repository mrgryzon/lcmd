//! What the Recycle Bin of Windows, or the trash on Linux, does not take.
//!
//! Such an item stays where it is and could only be deleted for good, which needs a
//! question first ([`crate::jobs::JobQuestion::NotRecyclable`]). Every other
//! failure (a file in use, no access) would stop a permanent
//! delete too and is an ordinary error.

use crate::VfsError;
use crate::i18n::gettext;

/// Why an item cannot be moved to the trash (the Recycle Bin).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CannotRecycle {
    /// No trash (no Recycle Bin) for where the item is. That is not always a
    /// whole disk: a btrfs subvolume of a disk with a trash may have none.
    #[error("{}", crate::i18n::gettext("there is no trash for this location"))]
    NoBin,
    /// Linux: a mount point is somewhere below the folder.
    #[error("{}", crate::i18n::gettext("another disk is mounted inside it"))]
    Mounted,
    #[error(
        "{}",
        crate::i18n::gettext("it is larger than the Recycle Bin of this drive")
    )]
    TooLarge,
    #[error("{}", crate::i18n::gettext("the path is too long for the Recycle Bin"))]
    PathTooLong,
    /// A name ending in a dot or a space.
    // Translators: a file whose name ends in a dot or a space.
    #[error(
        "{}",
        crate::i18n::gettext("the Recycle Bin cannot take it, use Shift+Delete")
    )]
    Name,
}

impl CannotRecycle {
    pub const ALL: [Self; 5] = [
        Self::NoBin,
        Self::Mounted,
        Self::TooLarge,
        Self::PathTooLong,
        Self::Name,
    ];

    /// The meaning of an `HRESULT` of the shell, `None` for other failures.
    #[must_use]
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            // COPYENGINE_E_RECYCLE_FORCE_NUKE and _BIN_NOT_FOUND.
            0x8027_0036 | 0x8027_003A => Some(Self::NoBin),
            // COPYENGINE_E_RECYCLE_SIZE_TOO_BIG.
            0x8027_0037 => Some(Self::TooLarge),
            // COPYENGINE_E_RECYCLE_PATH_TOO_LONG.
            0x8027_0038 => Some(Self::PathTooLong),
            _ => None,
        }
    }

    /// The reason in an error of [`crate::PlatformServices::trash`].
    #[must_use]
    pub fn of(error: &VfsError) -> Option<Self> {
        match error {
            VfsError::Io { source, .. } => source.get_ref()?.downcast_ref().copied(),
            _ => None,
        }
    }

    /// The sentence of the question, for one item or many.
    #[must_use]
    pub fn explanation(self) -> String {
        match self {
            Self::NoBin => gettext("There is no trash for this location."),
            Self::Mounted => gettext("Another disk is mounted inside."),
            Self::TooLarge => gettext("The Recycle Bin of this drive is too small."),
            Self::PathTooLong => gettext("The path is too long for the Recycle Bin."),
            Self::Name => {
                gettext("The Recycle Bin does not take names ending in a dot or a space.")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_bin_refuses_is_recognised() {
        assert_eq!(
            CannotRecycle::from_code(0x8027_0036),
            Some(CannotRecycle::NoBin)
        );
        // A sharing violation, and access denied.
        assert_eq!(CannotRecycle::from_code(0x8027_0027), None);
        assert_eq!(CannotRecycle::from_code(0x8007_0005), None);
        let error = |source| VfsError::Io {
            location: "a".to_owned(),
            source,
        };
        for reason in CannotRecycle::ALL {
            let refused = error(std::io::Error::other(reason));
            assert_eq!(CannotRecycle::of(&refused), Some(reason));
        }
        assert_eq!(
            CannotRecycle::of(&error(std::io::Error::other("in use"))),
            None
        );
    }

    /// A subvolume, or a mount with no trash folder, is not "the disk".
    #[test]
    fn an_item_without_a_trash_is_not_said_to_be_on_a_disk_without_one() {
        let reason = CannotRecycle::NoBin;
        for text in [reason.to_string(), reason.explanation()] {
            assert!(!text.contains("disk") && !text.contains("drive"), "{text}");
            assert!(text.contains("for this location"), "{text}");
        }
    }
}
