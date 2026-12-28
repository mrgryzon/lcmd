use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::Parser;

use crate::launch::open::{Initial, Target, parse_argument};

#[derive(Debug, Parser)]
#[allow(clippy::struct_excessive_bools)]
#[command(
    name = "lcmd",
    about = "lcmd",
    after_help = "Each LOCATION is a folder, a file (its folder opens with the cursor on it), \
a file:// URI, an sftp://, smb://, ftp://, ftps://, ftpis://, dav://, davs:// or network:// URI, or anything \
else the path bar accepts, such as trash:/// or a folder inside an archive (/a.zip!dir). The first one \
opens in the left panel, the second in the right panel, further ones as extra tabs of the right \
panel. A running instance opens every LOCATION as a new tab of its active panel instead, or \
with --new-window in a new window."
)]
pub struct Cli {
    #[arg(long)]
    pub version: bool,
    #[arg(long)]
    pub self_test: bool,
    #[arg(long, value_name = "FILE")]
    pub screenshot: Option<PathBuf>,
    #[arg(long, value_name = "DIR")]
    pub config_dir: Option<PathBuf>,
    #[arg(long, value_name = "NAME")]
    pub scenario: Option<String>,
    /// Location for the left panel.
    #[arg(long, value_name = "LOCATION")]
    pub left: Option<OsString>,
    /// Location for the right panel.
    #[arg(long, value_name = "LOCATION")]
    pub right: Option<OsString>,
    /// Open the locations in a new window of the running instance (a new window
    /// without locations if there are none); without a running instance it is
    /// an ordinary start.
    #[arg(long)]
    pub new_window: bool,
    /// Keep a diagnostic log for this run (also with `LCMD_DIAGNOSTICS=1`): GTK and
    /// GTK warnings, panics and the latest commands and dialogs, without file
    /// names or typed text, in the `logs` subfolder of the state folder.
    #[arg(long)]
    pub diagnostics: bool,
    /// Do not use the system input method (IME) for this run (also with
    /// `LCMD_NATIVE_INPUT=0`), as a way around crashes in GTK's Windows input
    /// method support. Dead keys and the right Alt key still work; input methods for
    /// Chinese, Japanese and Korean do not.
    #[arg(long)]
    pub no_native_input: bool,
    /// Handled by `GApplication` (D-Bus service activation).
    #[arg(long, hide = true)]
    pub gapplication_service: bool,
    #[arg(value_name = "LOCATION")]
    pub locations: Vec<OsString>,
}

impl Cli {
    /// Resolves the requested locations; unusable ones are reported in the
    /// second value and skipped.
    pub fn initial(&self, cwd: &Path) -> (Initial, Vec<String>) {
        let mut errors = Vec::new();
        let mut parse = |arg: &OsString| match parse_argument(arg, cwd) {
            Ok(target) => Some(target),
            Err(error) => {
                errors.push(error);
                None
            }
        };
        let left = self.left.as_ref().and_then(&mut parse);
        let right = self.right.as_ref().and_then(&mut parse);
        let positional: Vec<Target> = self.locations.iter().filter_map(&mut parse).collect();
        (Initial::assign(left, right, positional), errors)
    }
}

/// [`Cli::initial`] off the main thread, as the paths may be on a computer that
/// is off; a quick disk answers before this returns.
pub(crate) fn initial_within(
    cli: Cli,
    cwd: PathBuf,
    done: impl FnOnce(bool, Initial, Vec<String>) + 'static,
) {
    crate::places::navigation::answer_within(
        crate::places::navigation::LOCAL_ANSWER,
        move || {
            crate::operations::destination::held();
            let (initial, errors) = cli.initial(&cwd);
            (cli.new_window, initial, errors)
        },
        move |(new_window, initial, errors)| done(new_window, initial, errors),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_locations_and_flags() {
        // Three directories that exist everywhere.
        let temp = std::env::temp_dir();
        let program = std::env::current_exe().unwrap();
        let program_dir = program.parent().unwrap().to_path_buf();
        let current = std::env::current_dir().unwrap();
        let cli = Cli::try_parse_from([
            OsString::from("lcmd"),
            OsString::from("--right"),
            temp.clone().into_os_string(),
            program_dir.clone().into_os_string(),
            current.clone().into_os_string(),
        ])
        .unwrap();
        let (initial, errors) = cli.initial(&current);
        assert_eq!(errors.len(), 0);
        assert_eq!(initial.left, Some(Target::dir(program_dir)));
        assert_eq!(initial.right, Some(Target::dir(temp)));
        assert_eq!(initial.extra, vec![Target::dir(current)]);
    }

    #[test]
    fn reports_bad_locations_without_failing() {
        let temp = std::env::temp_dir();
        let uri = gio::prelude::FileExt::uri(&gio::File::for_path(&temp));
        let cli = Cli::try_parse_from(["lcmd", "/definitely/missing", uri.as_str(), "foo://bar"])
            .unwrap();
        let (initial, errors) = cli.initial(&temp);
        assert_eq!(errors.len(), 2);
        assert_eq!(initial.left, Some(Target::dir(temp)));
        assert_eq!(initial.right, None);
    }

    #[test]
    fn parses_the_new_window_flag() {
        let temp = std::env::temp_dir();
        let cli = Cli::try_parse_from([
            OsString::from("lcmd"),
            OsString::from("--new-window"),
            temp.clone().into_os_string(),
        ])
        .unwrap();
        assert!(cli.new_window);
        let (initial, errors) = cli.initial(&temp);
        assert_eq!(errors.len(), 0);
        assert_eq!(initial.left, Some(Target::dir(temp)));
        assert!(!Cli::try_parse_from(["lcmd", "/"]).unwrap().new_window);
    }

    #[test]
    fn parses_the_diagnostics_and_input_flags() {
        let cli = Cli::try_parse_from(["lcmd", "--diagnostics", "--no-native-input"]).unwrap();
        assert!(cli.diagnostics && cli.no_native_input);
        let cli = Cli::try_parse_from(["lcmd"]).unwrap();
        assert!(!cli.diagnostics && !cli.no_native_input);
    }

    #[test]
    fn accepts_the_gapplication_service_flag() {
        let cli = Cli::try_parse_from(["lcmd", "--gapplication-service"]).unwrap();
        assert!(cli.gapplication_service && cli.locations.is_empty());
    }
}
