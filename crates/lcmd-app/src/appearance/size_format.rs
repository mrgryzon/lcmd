//! The `general.size_units` setting: the format of every byte size shown in the UI.
//! Like [`crate::appearance::date_format`], the active format is process-wide state, set at
//! start-up and whenever the setting changes, so any widget code can call
//! [`format`].

use std::sync::RwLock;

use lcmd_core::SizeFormat;

static ACTIVE: RwLock<SizeFormat> = RwLock::new(SizeFormat::AutoIec);

/// Make `format` the one used by [`format`] and [`active`].
pub fn set_active(format: SizeFormat) {
    *ACTIVE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = format;
}

pub fn active() -> SizeFormat {
    *ACTIVE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `bytes` in the active format.
pub fn format(bytes: u64) -> String {
    active().format(bytes)
}
