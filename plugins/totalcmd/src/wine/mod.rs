//! Plugins for Windows on Linux, through Wine.
//!
//! The Windows build of this program loads the plugin and speaks lcmd's protocol, as on
//! Windows; Wine runs it. This part is the Linux program between lcmd and it:
//!
//! - [`prefix`] finds Wine and keeps a folder of its own for it (a "prefix"),
//! - [`bridge`] passes the frames of the protocol on in both directions,
//! - [`paths`] gives paths the form Windows expects, all that has to be translated.

pub mod bridge;
pub mod paths;
pub mod prefix;

use std::path::Path;

/// The Windows program in the folder of an installed plugin, for 64 or 32 bits. Next to
/// this program, where `install` looks for it, the one for 32 bits has another name.
pub const PROGRAM: &str = "lcmd-totalcmd.exe";
pub const PROGRAM_32: &str = "lcmd-totalcmd32.exe";

pub const NO_FLATPAK: &str = "Plugins for Windows cannot be used in the Flatpak of lcmd, as there is no Wine in \
     it. Use another package of lcmd.";

/// Whether this process runs in a Flatpak.
pub fn is_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}
