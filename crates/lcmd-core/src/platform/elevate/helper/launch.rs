//! Starting the helper process.
//!
//! [`spawn_helper`] starts any program with arguments, connects to its stdin and
//! stdout and does the handshake. The app passes `pkexec` and the helper's path
//! ([`helper_path_next_to`] of the `lcmd` executable); tests start the helper
//! directly, with the user's own rights. Nothing here decides how the helper is
//! elevated.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{HelperConnection, HelperError};

/// The helper's program name, without the platform's executable suffix.
pub const HELPER_PROGRAM: &str = "lcmd-helper";

/// Where the helper is installed: next to the `lcmd` executable `exe` (the
/// packages install both into one `bin` folder).
#[must_use]
pub fn helper_path_next_to(exe: &Path) -> PathBuf {
    let name = format!("{HELPER_PROGRAM}{}", std::env::consts::EXE_SUFFIX);
    exe.parent()
        .map_or_else(|| PathBuf::from(&name), |dir| dir.join(&name))
}

/// Where the packages install the helper (the polkit policy
/// `data/io.github.mrgryzon.lcmd.policy` names the same path): used when no
/// helper sits next to the `lcmd` executable.
pub const INSTALLED_HELPER: &str = "/usr/libexec/lcmd-helper";

/// The helper programs to try for the `lcmd` executable `exe`, in order: next to
/// it (a build folder), in the `libexec` folder of its prefix
/// (`<prefix>/bin/lcmd`, `<prefix>/libexec/lcmd-helper`), and [`INSTALLED_HELPER`].
#[must_use]
pub fn helper_candidates(exe: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![helper_path_next_to(exe)];
    if let Some(prefix) = exe.parent().and_then(Path::parent) {
        candidates.push(prefix.join("libexec").join(HELPER_PROGRAM));
    }
    candidates.push(PathBuf::from(INSTALLED_HELPER));
    candidates.dedup();
    candidates
}

/// The first of [`helper_candidates`] that is a file.
#[must_use]
pub fn find_helper(exe: &Path) -> Option<PathBuf> {
    helper_candidates(exe)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

/// Starts `program` with `args` and connects to it as a helper. Blocks until the
/// helper answers the handshake; with `pkexec` that includes the user's
/// authentication. The helper's stderr goes to lcmd's.
///
/// # Errors
///
/// [`HelperError::Start`] when the program cannot be started; when it ends before
/// answering, [`HelperError::AuthenticationCancelled`] or
/// [`HelperError::NotAuthorized`] for `pkexec`'s exit codes 126 and 127, otherwise
/// [`HelperError::Exited`]; [`HelperError::Version`] for another protocol version.
pub fn spawn_helper(
    program: &Path,
    args: &[impl AsRef<OsStr>],
) -> Result<HelperConnection, HelperError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| HelperError::Start(error.to_string()))?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        // Both were requested as pipes above; nothing to talk to otherwise.
        let _ = child.kill();
        let _ = child.wait();
        return Err(HelperError::Start("no pipes".to_owned()));
    };
    HelperConnection::connect_with_child(Box::new(stdout), Box::new(stdin), Some(child))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_is_installed_next_to_lcmd() {
        let exe = std::env::temp_dir().join("bin").join("lcmd");
        let helper = helper_path_next_to(&exe);
        assert_eq!(helper.parent(), exe.parent());
        assert!(
            helper
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(HELPER_PROGRAM)
        );
    }

    #[test]
    fn the_installed_helper_is_the_last_resort() {
        let candidates = helper_candidates(Path::new("/opt/lcmd/bin/lcmd"));
        assert_eq!(candidates.len(), 3);
        assert_eq!(
            candidates[0],
            Path::new("/opt/lcmd/bin")
                .join(format!("{HELPER_PROGRAM}{}", std::env::consts::EXE_SUFFIX))
        );
        assert_eq!(
            candidates[1],
            Path::new("/opt/lcmd/libexec").join(HELPER_PROGRAM)
        );
        assert_eq!(candidates[2], Path::new(INSTALLED_HELPER));
        // For /usr the prefix's libexec is the installed path.
        assert_eq!(helper_candidates(Path::new("/usr/bin/lcmd")).len(), 2);
    }

    #[test]
    fn a_missing_program_cannot_be_started() {
        let missing = std::env::temp_dir().join("lcmd-no-such-helper-program");
        let error = spawn_helper(&missing, &[] as &[&str]).unwrap_err();
        assert!(matches!(error, HelperError::Start(_)), "{error:?}");
    }

    #[cfg(unix)]
    #[test]
    fn exit_codes_of_pkexec_say_why_the_helper_did_not_start() {
        for (code, expected) in [
            ("126", HelperError::AuthenticationCancelled),
            ("127", HelperError::NotAuthorized),
            ("1", HelperError::Exited),
        ] {
            // A stand-in for pkexec that exits without answering.
            let error =
                spawn_helper(Path::new("/bin/sh"), &["-c", &format!("exit {code}")]).unwrap_err();
            assert_eq!(error, expected, "exit {code}");
        }
    }
}
