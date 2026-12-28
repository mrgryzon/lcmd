#[cfg(test)]
pub(crate) mod cloud_tests;
// The scripted FTP server and the throwaway certificates of the `lcmd-ftp`
// tests.
#[cfg(all(test, unix))]
#[path = "../../../../lcmd-ftp/tests/common/certificate.rs"]
#[allow(dead_code, clippy::cast_possible_truncation)]
pub(crate) mod certificate;
#[cfg(all(test, unix))]
#[path = "../../../../lcmd-ftp/tests/common/fake.rs"]
#[allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::struct_excessive_bools
)]
pub(crate) mod fake;
#[cfg(all(test, unix))]
pub(crate) mod ftp_tests;
#[cfg(test)]
pub(crate) mod net_locations_form_tests;
#[cfg(all(test, unix))]
pub(crate) mod net_locations_tests;
#[cfg(test)]
pub(crate) mod remote_image_tests;
#[cfg(test)]
pub(crate) mod remote_refresh_tests;
#[cfg(test)]
pub(crate) mod remote_scheme_tests;
#[cfg(all(test, unix))]
pub(crate) mod sftp_auth_tests;
