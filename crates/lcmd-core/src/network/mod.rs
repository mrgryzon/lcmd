//! Saved network locations and their credentials (no GTK, no GIO).
//!
//! Locations are `[[network.locations]]` entries of the settings file. Their
//! passwords are kept by a [`CredentialStore`]: the system keyring
//! (implemented in `lcmd-gio`) or [`EncryptedSettingsStore`] (see the threat
//! model in [`encrypted`]).

pub mod cloud;
mod credentials;
pub mod encrypted;
mod keyed;
pub mod known_hosts;
mod location;
pub mod plugin_passwords;
pub mod ssh;
pub mod ssh_alias;
pub mod ssh_hostkey;

pub use cloud::{
    CloudProvider, CloudUri, SessionCloudConnection, check_new_container_name, cloud_root_parent,
    is_cloud_account_browsable, is_cloud_root, is_cloud_uri, set_cloud_account_browsable,
};
pub use credentials::{
    Backend, CredentialError, CredentialStore, Lookup, MemoryCredentialStore, Secret,
    forget_secret, keyring_label, lookup_secret, store_secret,
};
pub use encrypted::{CredentialKey, EncryptedSettingsStore, credential_key_path};
pub use keyed::{MAX_KEYED_PASSWORDS, forget_keyed, lookup_password};
pub(crate) use keyed::{is_sealed, slot_of};
pub use location::{
    CredentialMode, CredentialState, CredentialStorage, LocationProblem, NAME_ENCODINGS,
    NetworkLocation, Protocol, ServerAddress, UriProblem, ensure_location_ids, name_code_page,
    new_location_id, split_uri_user, uri_with_user, valid_server_uri,
};

/// What a connection says when the server's name gives no address: nothing
/// was asked of any server.
#[must_use]
pub fn name_lookup_failed() -> String {
    crate::i18n::gettext(
        "The server’s name could not be looked up. The name may be wrong, or there may be \
         no network connection.",
    )
}

/// Whether a folder at the `Remote` location `uri` reports changes made
/// through it (or by others) to a directory monitor, so that its panel
/// refreshes by itself.
///
/// Only `file://` does: `GVfs` network backends (sftp, smb, ftp, dav, nfs, …)
/// implement no change notification, and cloud object stores have none
/// either. The panels showing any other remote folder are reloaded by the
/// application after every operation it performs.
#[must_use]
pub fn remote_reports_changes(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("file"))
}

#[cfg(test)]
mod change_notification_tests {
    use super::remote_reports_changes;

    #[test]
    fn only_file_uris_report_changes() {
        assert!(remote_reports_changes("file:///tmp/x"));
        assert!(remote_reports_changes("FILE:///tmp/x"));
        for uri in [
            "sftp://host/home/me",
            "smb://host/share",
            "ftp://host/",
            "dav://host/dir",
            "davs://host/dir",
            "nfs://host/export",
            "s3://bucket/key",
            "az://container/",
            "admin:///etc",
            "no-scheme",
            "",
        ] {
            assert!(!remote_reports_changes(uri), "{uri}");
        }
    }
}
