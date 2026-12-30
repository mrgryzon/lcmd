//! A shell in a WSL distribution, in the embedded terminal of Windows: how it
//! is started, and what the terminal knows about it while it runs. Paths and
//! reports are [`lcmd_core::wsl`].
//!
//! `wsl.exe` runs a small `sh` script that goes to the panel's folder and
//! starts the user's login shell with the integration of
//! [`crate::shell_integration`], passed in environment variables that
//! `WSLENV` carries over. bash and zsh read the login files as `wsl` itself
//! does. The reports are window titles, each written as the last title of the
//! prompt: a title that another one follows at once never leaves the Windows
//! console.
//!
//! Folders follow each other through a typed `cd` with the path of the
//! distribution; a folder it cannot reach is said once and the shell stays
//! where it is. Before its first start is set up, a distribution gets a plain
//! `wsl` and nothing is typed into it.
//!
//! Anything that writes to the terminal can set a title, so each shell gets a
//! secret that its reports carry ([`lcmd_core::wsl::parse_report`]). It comes
//! in `$LCMD_TOKEN`, which the script unsets before it runs anything, and is
//! handed to the shell outside its environment, as `/etc` and fish's
//! `config.fish` run before the integration does: bash and fish read it from a
//! file descriptor, zsh from the shim's `.zshenv`. There it is a variable that
//! is not exported.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use lcmd_core::wsl::{self, Distribution, Message, Mounts, Report, StartDirectory};

use crate::shell_integration::{BASH_RC, FISH_INIT, Launch, Reports, ShellKind, ZSH_ENV, ZSH_RC};

/// Started as `sh -c`: goes to the folder of `$LCMD_LINUX_DIR` or
/// `$LCMD_WINDOWS_DIR` and starts the login shell.
const BOOTSTRAP: &str = r#"unset lcmd_token
lcmd_token=$LCMD_TOKEN
unset LCMD_TOKEN
cd "$HOME" 2>/dev/null
dir=$LCMD_LINUX_DIR
[ -n "$LCMD_WINDOWS_DIR" ] && dir=$(wslpath -u "$LCMD_WINDOWS_DIR" 2>/dev/null)
case $dir in /*) cd "$dir" 2>/dev/null ;; esac
unset LCMD_LINUX_DIR LCMD_WINDOWS_DIR dir
shell=$(getent passwd "$(id -u)" | cut -d: -f7)
[ -n "$shell" ] && [ -x "$shell" ] || shell=${SHELL:-/bin/sh}
case ${shell##*/} in
    bash)
        exec "$shell" -c 'unset t; IFS= read -r t <&3; exec 3<&-
            exec "$0" --rcfile <(printf "__lcmd_token=%s\n" "$t"; printf %s "$LCMD_BASH_RC") -i' \
            "$shell" 3<<TOKEN
$lcmd_token
TOKEN
        ;;
    zsh)
        if dir=$(mktemp -d "${TMPDIR:-/tmp}/lcmd.XXXXXX"); then
            printf 'typeset -g __lcmd_token=%s; typeset +x __lcmd_token\n' "$lcmd_token" >"$dir/.zshenv"
            printf %s "$LCMD_ZSH_ENV" >>"$dir/.zshenv"
            printf %s "$LCMD_ZSH_PROFILE" >"$dir/.zprofile"
            printf %s "$LCMD_ZSH_RC" >"$dir/.zshrc"
            [ -n "${ZDOTDIR+set}" ] && export LCMD_USER_ZDOTDIR="$ZDOTDIR"
            unset LCMD_BASH_RC LCMD_ZSH_ENV LCMD_ZSH_PROFILE LCMD_ZSH_RC LCMD_FISH_INIT
            LCMD_ZSH_DIR=$dir ZDOTDIR=$dir exec "$shell" -l -i
        fi
        exec "$shell" -l ;;
    fish)
        exec "$shell" -l --init-command "$LCMD_FISH_INIT" 3<<TOKEN
$lcmd_token
TOKEN
        ;;
    *)
        # No integration: only the mounted drives, for the typed `cd`.
        table=$(grep drvfs "${LCMD_WSL_MOUNTS:-/proc/mounts}" | od -An -v -tx1 | tr -s ' \n' '  ')
        [ -n "$table" ] && table=$(printf '%%%s' $table)
        printf '\033]2;lcmd:wsl:%s:#lcmd-shell=other&lcmd-mounts=%s\007' "$lcmd_token" "$table"
        unset LCMD_BASH_RC LCMD_ZSH_ENV LCMD_ZSH_PROFILE LCMD_ZSH_RC LCMD_FISH_INIT table
        exec "$shell" -l ;;
esac
"#;

/// What replaces the `~/.bashrc` line of [`BASH_RC`]: `--rcfile` leaves the
/// login files out, which a plain `wsl` reads.
const BASH_LOGIN: &str = r#"export -n __lcmd_token
unset LCMD_BASH_RC LCMD_ZSH_ENV LCMD_ZSH_PROFILE LCMD_ZSH_RC LCMD_FISH_INIT
if [ -f /etc/profile ]; then . /etc/profile; fi
__lcmd_profile=
for __lcmd_file in ~/.bash_profile ~/.bash_login ~/.profile; do
    if [ -r "$__lcmd_file" ]; then __lcmd_profile=$__lcmd_file; break; fi
done
if [ -n "$__lcmd_profile" ]; then . "$__lcmd_profile"; fi
# Most profiles read ~/.bashrc themselves.
if [ -f ~/.bashrc ] && ! grep -qs '^[^#]*bashrc' "${__lcmd_profile:-/dev/null}"; then . ~/.bashrc; fi
unset __lcmd_profile __lcmd_file
"#;

/// The line of [`BASH_RC`] that [`BASH_LOGIN`] replaces.
const BASH_USER_RC: &str = "if [ -f ~/.bashrc ]; then . ~/.bashrc; fi\n";

/// After [`BASH_RC`]: the report with the mounted drives, at the end of `PS1`,
/// and put back there when a hook rebuilds the prompt.
const BASH_WSL: &str = r#"__lcmd_count=0
__lcmd_encode() {
    local LC_ALL=C __lcmd_char __lcmd_index
    __lcmd_url=
    for ((__lcmd_index = 0; __lcmd_index < ${#1}; __lcmd_index++)); do
        __lcmd_char=${1:__lcmd_index:1}
        case $__lcmd_char in
            [A-Za-z0-9/._~-]) __lcmd_url+=$__lcmd_char ;;
            *) printf -v __lcmd_char '%%%02X' "'$__lcmd_char"; __lcmd_url+=$__lcmd_char ;;
        esac
    done
}
__lcmd_osc7() {
    local __lcmd_url __lcmd_line __lcmd_table= __lcmd_status=${1:+&lcmd-status=$1}
    while IFS= read -r __lcmd_line; do
        case $__lcmd_line in *drvfs*) __lcmd_table+=$__lcmd_line$'\n' ;; esac
    done <"${LCMD_WSL_MOUNTS:-/proc/mounts}"
    __lcmd_encode "$__lcmd_table"
    __lcmd_table=$__lcmd_url
    __lcmd_encode "$PWD"
    __lcmd_count=$((__lcmd_count + 1))
    __lcmd_title="lcmd$__lcmd_count:wsl:$__lcmd_token:$__lcmd_url#lcmd-ack=${__lcmd_ack:-0}$__lcmd_status&lcmd-shell=bash&lcmd-mounts=$__lcmd_table"
    # Also when the user's files have `set -a`.
    export -n __lcmd_title
}
__lcmd_prompt_command() {
    __lcmd_osc7 "$__lcmd_s"
    case $PS1 in *__lcmd_title*) ;; *) PS1="$PS1"'\[\e]2;${__lcmd_title}\a\]' ;; esac
    return "$__lcmd_s"
}
"#;

/// The `.zprofile` of the shim: the user's own, between `.zshenv` and `.zshrc`.
const ZSH_PROFILE: &str = r"# Generated by lcmd for its embedded terminal.
__lcmd_shim_dir=$ZDOTDIR
if [[ $__lcmd_user_zdotdir == __lcmd_unset ]]; then
    unset ZDOTDIR
else
    ZDOTDIR=$__lcmd_user_zdotdir
fi
if [[ -f ${ZDOTDIR:-$HOME}/.zprofile ]]; then source ${ZDOTDIR:-$HOME}/.zprofile; fi
__lcmd_user_zdotdir=${ZDOTDIR-__lcmd_unset}
ZDOTDIR=$__lcmd_shim_dir
unset __lcmd_shim_dir
";

/// Before [`ZSH_RC`]: the shim's files are removed once zsh has them.
const ZSH_CLEANUP: &str = r"if [[ -n $LCMD_ZSH_DIR ]]; then
    # A `compinit` of `/etc/zsh/zshrc` (Ubuntu) leaves its dump here.
    command rm -f -- $LCMD_ZSH_DIR/.zshenv $LCMD_ZSH_DIR/.zprofile $LCMD_ZSH_DIR/.zshrc $LCMD_ZSH_DIR/.zcompdump*(N)
    command rmdir -- $LCMD_ZSH_DIR
    unset LCMD_ZSH_DIR
fi 2>/dev/null
";

/// After [`ZSH_RC`]: as [`BASH_WSL`]. The title is written into the prompt as
/// it is, so that nothing depends on `promptsubst`.
const ZSH_WSL: &str = r#"typeset -g __lcmd_count=0
__lcmd_encode() {
    emulate -L zsh
    local LC_ALL=C text=$1 char index
    typeset -g REPLY=
    for (( index = 1; index <= ${#text}; index++ )); do
        char=$text[index]
        if [[ $char == [A-Za-z0-9/._~-] ]]; then
            REPLY+=$char
        else
            printf -v char '%%%02X' "'$char"
            REPLY+=$char
        fi
    done
}
__lcmd_osc7() {
    emulate -L zsh
    local table url status_part=${1:+&lcmd-status=$1} mark=$'%{\e]2;lcmd'
    local -a lines
    lines=(${(M)${(f)"$(<${LCMD_WSL_MOUNTS:-/proc/mounts})"}:#*drvfs*})
    __lcmd_encode "${(F)lines}"
    table=$REPLY
    __lcmd_encode "$PWD"
    url=$REPLY
    (( __lcmd_count++ ))
    # Braces: `$name:w` would be a modifier.
    local report="${url}#lcmd-ack=${__lcmd_ack}${status_part}&lcmd-shell=zsh&lcmd-mounts=${table}"
    # `%99v` is the token: `$PS1` does not show it.
    psvar[99]=$__lcmd_token
    typeset +x PSVAR
    PS1=${PS1%%"$mark"*}$'%{\e]2;lcmd'${__lcmd_count}':wsl:%99v:'${report//\%/%%}$'\a%}'
}
"#;

/// After [`FISH_INIT`]: fish writes a title of its own after the prompt, so its
/// title is the report.
const FISH_WSL: &str = r##"set -g __lcmd_token
read -g __lcmd_token </dev/fd/3
set -g __lcmd_count 0
set -g __lcmd_title
# The report has a name of its own: fish 4.0 defines `__fish_update_cwd_osc`
# again at its first prompt, over whatever was there.
function __fish_update_cwd_osc
end
function __lcmd_title_report --on-variable PWD --on-event fish_prompt
    set -l ack "#lcmd-ack=$__lcmd_ack"
    set -q __lcmd_status; and set ack "$ack&lcmd-status=$__lcmd_status"
    set -e __lcmd_status
    set -l mounts /proc/mounts
    set -q LCMD_WSL_MOUNTS; and set mounts $LCMD_WSL_MOUNTS
    set -l lines (string match -- '*drvfs*' <$mounts)
    set -l table (string join \n -- $lines | string escape --style=url | string join %0A)
    set -l folder (string escape --style=url -- $PWD)
    set -g __lcmd_count (math $__lcmd_count + 1)
    set -g __lcmd_title "lcmd$__lcmd_count:wsl:$__lcmd_token:$folder$ack&lcmd-shell=fish&lcmd-mounts=$table"
end
# `read` asks for a title while it waits, as for a prompt: the last report
# would say that the command has ended.
function __lcmd_running_start --on-event fish_preexec
    set -g __lcmd_running
end
function __lcmd_running_end --on-event fish_postexec --on-event fish_prompt
    set -e __lcmd_running
end
function fish_title
    if set -q argv[1]; or set -q __lcmd_running
        echo "lcmd:wsl:$__lcmd_token:#lcmd-busy"
    else
        echo -- $__lcmd_title
    end
end
set -e LCMD_BASH_RC LCMD_ZSH_ENV LCMD_ZSH_PROFILE LCMD_ZSH_RC LCMD_FISH_INIT
"##;

/// The variables that carry the scripts and the token into the distribution.
const VARIABLES: [&str; 8] = [
    "LCMD_TOKEN",
    "LCMD_LINUX_DIR",
    "LCMD_WINDOWS_DIR",
    "LCMD_BASH_RC",
    "LCMD_ZSH_ENV",
    "LCMD_ZSH_PROFILE",
    "LCMD_ZSH_RC",
    "LCMD_FISH_INIT",
];

/// The busy report of [`BASH_RC`], in a title, and the one with the token.
const BASH_BUSY: (&str, &str) = (
    "lcmd:file:///#lcmd-busy",
    "lcmd:wsl:${__lcmd_token}:#lcmd-busy",
);

/// The same for the `printf` of [`ZSH_RC`] and [`FISH_INIT`].
const PRINTF_BUSY: (&str, &str) = (
    r"lcmd:file:///#lcmd-busy\a'",
    r#"lcmd:wsl:%s:#lcmd-busy\a' "$__lcmd_token""#,
);

/// The scripts, as the variables carry them.
fn scripts(directory: StartDirectory) -> [String; 7] {
    let title = |script: &str, (busy, with_token): (&str, &str)| {
        Reports::Title.apply(script).replace(busy, with_token)
    };
    let (linux, windows) = match directory {
        StartDirectory::Linux(path) => (path, String::new()),
        StartDirectory::Windows(path) => (String::new(), path),
        StartDirectory::Home => (String::new(), String::new()),
    };
    [
        linux,
        windows,
        title(
            &format!(
                "{}{BASH_WSL}",
                BASH_RC.replacen(BASH_USER_RC, BASH_LOGIN, 1)
            ),
            BASH_BUSY,
        ),
        ZSH_ENV.to_owned(),
        ZSH_PROFILE.to_owned(),
        title(&format!("{ZSH_CLEANUP}{ZSH_RC}{ZSH_WSL}"), PRINTF_BUSY),
        title(&format!("{FISH_INIT}{FISH_WSL}"), PRINTF_BUSY),
    ]
}

/// How to start a shell in `distribution`, in the folder `directory`.
/// `arguments` are the user's own for `wsl.exe`: then, and before the
/// distribution is set up, it is started without integration.
pub(crate) fn prepare(
    distribution: &Distribution,
    directory: &Path,
    arguments: &[String],
    token: &str,
) -> Launch {
    let mut argv = vec![
        wsl::program().to_string_lossy().into_owned(),
        "--distribution".to_owned(),
        distribution.name.clone(),
    ];
    let plain = distribution.first_run || !arguments.is_empty() || token.is_empty();
    let mut env = Vec::new();
    if plain {
        argv.extend(arguments.iter().cloned());
    } else {
        argv.extend(["--exec", "sh", "-c", BOOTSTRAP].map(str::to_owned));
        let directory = directory.to_str().map_or(StartDirectory::Home, |path| {
            wsl::start_directory(&distribution.name, path)
        });
        env.extend(
            VARIABLES
                .iter()
                .zip(std::iter::once(token.to_owned()).chain(scripts(directory)))
                .map(|(name, value)| format!("{name}={value}")),
        );
        env.push(format!(
            "WSLENV={}",
            wsl::wslenv(std::env::var("WSLENV").ok().as_deref(), &VARIABLES)
        ));
    }
    Launch {
        argv,
        env,
        kind: ShellKind::Other,
        integrated: !plain,
        sync_file: None,
    }
}

/// Where the shell has to go to show a folder of the panel.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The shell has not said yet what it has mounted.
    NotYet,
    Unreachable,
    /// The path in the distribution.
    Path(String),
}

/// What a report means for the terminal.
pub(crate) struct Reported {
    /// The kind of the shell that runs.
    pub kind: ShellKind,
    /// The folder of its prompt as the panel names it, with the
    /// acknowledgement and the exit status; `None` for a greeting.
    pub prompt: Option<(PathBuf, Option<u64>, Option<i32>)>,
    /// A folder the shell did not start in because it is not reachable.
    pub unreachable: Option<PathBuf>,
}

/// What is known about the shell of a distribution.
pub(crate) struct Session {
    pub distribution: String,
    /// The secret of the shell's reports; empty accepts none.
    token: String,
    /// Its first start sets it up: nothing is typed into it.
    pub setup: bool,
    mounts: Option<Mounts>,
    /// The shell's folder, in the distribution and as the panel names it.
    linux: Option<String>,
    folder: Option<PathBuf>,
    /// The folder the shell was asked to start in, until its first prompt.
    start: Option<PathBuf>,
    /// The path of the last `cd`.
    sent: Option<String>,
    /// The panel shows a folder the shell cannot reach.
    stranded: bool,
    /// The folders that were said to be unreachable.
    told: HashSet<PathBuf>,
}

impl Session {
    pub(crate) fn new(distribution: &Distribution, start: &Path, token: String) -> Self {
        Self {
            distribution: distribution.name.clone(),
            token,
            setup: distribution.first_run,
            mounts: None,
            linux: None,
            folder: None,
            start: Some(start.to_path_buf()),
            sent: None,
            stranded: false,
            told: HashSet::new(),
        }
    }

    /// What a title of the terminal says, when it is this shell's.
    pub(crate) fn parse(&self, uri: &str) -> Option<Message> {
        wsl::parse_report(uri, &self.token)
    }

    /// The path of `folder` in the distribution, when it is known and there is
    /// one.
    pub(crate) fn to_linux(&self, folder: &Path) -> Option<String> {
        self.mounts
            .as_ref()?
            .to_linux(&self.distribution, folder.to_str()?)
    }

    /// Whether the shell has said what it has mounted.
    pub(crate) fn knows_mounts(&self) -> bool {
        self.mounts.is_some()
    }

    pub(crate) fn target(&self, folder: &Path) -> Target {
        if self.mounts.is_none() {
            return Target::NotYet;
        }
        self.to_linux(folder)
            .map_or(Target::Unreachable, Target::Path)
    }

    /// The panel shows `folder`, which is not reachable: whether that is still
    /// to be said.
    pub(crate) fn strand(&mut self, folder: &Path) -> bool {
        self.stranded = true;
        self.told.insert(folder.to_path_buf())
    }

    /// Whether the panel shows a folder the shell cannot reach.
    pub(crate) fn stranded(&self) -> bool {
        self.stranded
    }

    /// A `cd` to `path` was made for the shell.
    pub(crate) fn sent(&mut self, path: String) {
        self.sent = Some(path);
        self.stranded = false;
    }

    /// The shell's own folder, as the panel would name it.
    pub(crate) fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    /// Take in `report`. `requested` is the folder the terminal last asked
    /// for, `deferred` whether its `cd` is still to be sent, `superseded`
    /// whether a `cd` after the one the report acknowledges is on its way.
    pub(crate) fn report(
        &mut self,
        report: Report,
        requested: &Path,
        deferred: bool,
        superseded: bool,
    ) -> Reported {
        let kind = match report.shell.as_str() {
            "bash" => ShellKind::Bash,
            "zsh" => ShellKind::Zsh,
            "fish" => ShellKind::Fish,
            _ => ShellKind::Other,
        };
        self.mounts = Some(report.mounts);
        let Some(linux) = report.directory else {
            return Reported {
                kind,
                prompt: None,
                unreachable: None,
            };
        };
        // The panel's own spelling of the folder (`\\wsl$`, `\\?\`, another
        // case of a drive) is kept while it names the shell's.
        let folder = if self.to_linux(requested).as_ref() == Some(&linux) {
            Some(requested.to_path_buf())
        } else {
            self.mounts
                .as_ref()
                .and_then(|mounts| mounts.to_windows(&self.distribution, &linux))
                .map(PathBuf::from)
        };
        let mut unreachable = None;
        if let Some(start) = self.start.take()
            && start == requested
            && !deferred
            && self.to_linux(&start).is_none()
            && self.strand(&start)
        {
            unreachable = Some(start);
        }
        let previous = self.linux.replace(linux.clone());
        self.folder.clone_from(&folder);
        // While the panel shows a folder the shell cannot reach, only a
        // folder the shell went to by itself moves the panel.
        let stays = self.stranded
            && (superseded
                || previous.is_none_or(|previous| previous == linux)
                || self.sent.as_ref() == Some(&linux));
        if !stays {
            self.stranded = false;
        }
        let folder = folder
            .filter(|_| !stays)
            .unwrap_or_else(|| requested.to_path_buf());
        Reported {
            kind,
            prompt: Some((folder, report.ack, report.status)),
            unreachable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "t0k";

    const MOUNTS: &str = "lcmd-mounts=C%3A%20/mnt/c%20drvfs%20rw%0A";

    fn report(path: &str, ack: u64) -> Report {
        let uri = format!("wsl:{TOKEN}:{path}#lcmd-ack={ack}&lcmd-shell=bash&{MOUNTS}");
        match wsl::parse_report(&uri, TOKEN).unwrap() {
            Message::Report(report) => report,
            Message::Busy => unreachable!(),
        }
    }

    fn session(start: &str) -> Session {
        let distribution = Distribution {
            name: "Ubuntu".into(),
            first_run: false,
        };
        Session::new(&distribution, Path::new(start), TOKEN.to_owned())
    }

    #[test]
    fn a_folder_that_is_not_reachable_is_said_once_and_keeps_the_panel() {
        let start = Path::new(r"\\server\share");
        let mut session = session(r"\\server\share");
        assert_eq!(session.target(start), Target::NotYet);
        // The shell started at home: the panel is not sent there.
        let first = session.report(report("/home/a", 0), start, false, false);
        assert_eq!(first.unreachable.as_deref(), Some(start));
        assert_eq!(first.prompt.unwrap().0, start);
        assert_eq!(
            session.folder(),
            Some(Path::new(r"\\wsl.localhost\Ubuntu\home\a"))
        );
        assert_eq!(session.target(start), Target::Unreachable);
        assert!(!session.strand(start), "said already");
        // Another prompt in the same folder.
        let again = session.report(report("/home/a", 0), start, false, false);
        assert_eq!(again.prompt.unwrap().0, start);
        // A `cd` typed in the terminal is followed.
        let moved = session.report(report("/mnt/c/x", 0), start, false, false);
        assert_eq!(moved.prompt.unwrap().0, Path::new(r"C:\x"));
    }

    #[test]
    fn a_report_of_the_folder_asked_for_keeps_the_panels_spelling() {
        let start = Path::new(r"\\wsl$\Ubuntu\home");
        let mut session = session(r"\\wsl$\Ubuntu\home");
        let first = session.report(report("/home", 0), start, false, false);
        assert_eq!(first.prompt.unwrap().0, start);
        assert_eq!(first.unreachable, None);
        assert_eq!(first.kind, ShellKind::Bash);
    }

    #[test]
    fn a_late_report_of_the_last_cd_does_not_move_the_panel_back() {
        let mut session = session(r"C:\");
        session.report(report("/mnt/c", 0), Path::new(r"C:\"), false, false);
        session.sent("/mnt/c/a".into());
        let share = Path::new(r"\\server\share");
        assert!(session.strand(share));
        let late = session.report(report("/mnt/c/a", 1), share, false, false);
        assert_eq!(late.prompt.unwrap().0, share);
        assert_eq!(session.folder(), Some(Path::new(r"C:\a")));
    }

    #[test]
    fn a_report_without_the_token_is_not_the_shells() {
        let session = session(r"C:\");
        let forged = "/x#lcmd-ack=0&lcmd-shell=bash&lcmd-mounts=";
        for uri in [
            format!("wsl:{forged}"),
            format!("wsl:other:{forged}"),
            "wsl:#lcmd-busy".to_owned(),
            "file:///#lcmd-busy".to_owned(),
        ] {
            assert_eq!(session.parse(&uri), None, "{uri}");
        }
        assert!(session.parse(&format!("wsl:{TOKEN}:{forged}")).is_some());
    }

    #[test]
    fn the_login_files_replace_the_user_file_line() {
        let [_, _, bash, ..] = scripts(StartDirectory::Home);
        assert!(bash.contains("/etc/profile"));
        assert!(!bash.contains(BASH_USER_RC));
        assert!(BASH_RC.contains(BASH_USER_RC));
        for script in scripts(StartDirectory::Home) {
            assert!(!script.contains("\\e]7;file:"), "reports go in titles");
            assert!(!script.contains("file:///#lcmd-busy"), "without the token");
        }
    }

    #[test]
    fn a_distribution_that_is_not_set_up_starts_plain() {
        let mut distribution = Distribution {
            name: "Ubuntu".into(),
            first_run: true,
        };
        let launch = prepare(&distribution, Path::new(r"C:\x"), &[], TOKEN);
        assert_eq!(launch.argv[1..], ["--distribution", "Ubuntu"]);
        assert!(!launch.integrated && launch.env.is_empty());
        distribution.first_run = false;
        // Without a token there is nothing to trust the reports by.
        let launch = prepare(&distribution, Path::new(r"C:\x"), &[], "");
        assert!(!launch.integrated);
        let launch = prepare(&distribution, Path::new(r"C:\x"), &[], TOKEN);
        assert!(launch.env.iter().any(|v| v == "LCMD_TOKEN=t0k"));
        assert!(!launch.argv.iter().any(|v| v.contains(TOKEN)));
        assert_eq!(launch.argv[3..6], ["--exec", "sh", "-c"]);
        assert!(launch.env.iter().any(|v| v == r"LCMD_WINDOWS_DIR=C:\x"));
        assert!(launch.env.iter().any(|v| v.starts_with("WSLENV=")));
    }
}

/// The bootstrap and the integration in real shells, with a stand-in for
/// `wsl.exe` and `wslpath` (`tests/fixtures/wsl`).
#[cfg(all(test, unix, builtin_terminal))]
mod shell_tests {
    use super::*;
    use std::time::{Duration, Instant};

    use alacritty_terminal::event::{Event, WindowSize};

    use crate::patience::PATIENCE;
    use crate::shell_integration::cd_input;
    use crate::term::SpawnRequest;
    use crate::term::builtin::emulator::{Emulator, Listener};
    use crate::term::builtin::title_report;

    const TOKEN: &str = "5ec4e7f00d5ec4e7f00d5ec4e7f00d42";

    /// A "distribution": a home, a Windows drive and where it is mounted.
    struct Distro {
        root: PathBuf,
        home: PathBuf,
        drive: PathBuf,
        mount: PathBuf,
    }

    impl Distro {
        fn new(name: &str, shell: &str) -> Self {
            let root = std::env::temp_dir().join(format!("lcmd-wsl-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let (home, drive, mount) = (root.join("home"), root.join("drive"), root.join("mnt"));
            std::fs::create_dir_all(home.join(".config/fish")).unwrap();
            std::fs::create_dir_all(root.join("tmp")).unwrap();
            std::fs::create_dir_all(drive.join("a b/it's \"q\"")).unwrap();
            std::os::unix::fs::symlink(&drive, &mount).unwrap();
            std::fs::write(
                root.join("mounts"),
                format!("{} {} drvfs rw 0 0\n", drive.display(), mount.display()),
            )
            .unwrap();
            let variables = [
                ("HOME", home.clone()),
                ("TMPDIR", root.join("tmp")),
                ("XDG_CONFIG_HOME", home.join(".config")),
                ("XDG_DATA_HOME", home.join(".local/share")),
                ("LCMD_TEST_SHELL", PathBuf::from(shell)),
                ("LCMD_WSL_MOUNTS", root.join("mounts")),
                ("LCMD_TEST_DRIVE", drive.clone()),
                ("LCMD_TEST_MOUNT", mount.clone()),
            ]
            .map(|(name, value)| format!("export {name}='{}'\n", value.display()))
            .concat();
            std::fs::write(root.join("env"), variables).unwrap();
            let fixture = std::env::current_dir()
                .unwrap()
                .join("tests/fixtures/wsl/wsl");
            std::os::unix::fs::symlink(fixture, root.join("wsl")).unwrap();
            Self {
                root,
                home,
                drive,
                mount,
            }
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.home.join(name), text).unwrap();
        }

        fn spawn(&self, directory: &Path) -> Shell {
            let distribution = Distribution {
                name: "Test".into(),
                first_run: false,
            };
            wsl::set_stand_in(Some((self.root.join("wsl"), vec![distribution.clone()])));
            let launch = prepare(&distribution, directory, &[], TOKEN);
            wsl::set_stand_in(None);
            let (listener, events, _) = Listener::channel();
            let request = SpawnRequest {
                directory: "/".to_owned(),
                argv: launch.argv,
                env: launch.env,
            };
            let size = WindowSize {
                num_lines: 24,
                num_cols: 200,
                cell_width: 8,
                cell_height: 16,
            };
            Shell {
                emulator: Emulator::spawn(&request, 100, size, listener).unwrap(),
                events,
                titles: Vec::new(),
            }
        }
    }

    impl Drop for Distro {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    struct Shell {
        emulator: Emulator,
        events: async_channel::Receiver<Event>,
        titles: Vec<String>,
    }

    impl Shell {
        /// Waits for a report that `wanted` accepts, then until no more
        /// titles come: the report has to be the last one of its prompt, as
        /// the Windows console forwards no other.
        fn report(&mut self, wanted: impl Fn(&Report) -> bool) -> Report {
            let deadline = Instant::now() + PATIENCE;
            let mut found = None;
            let mut quiet = Instant::now();
            loop {
                while let Ok(event) = self.events.try_recv() {
                    match event {
                        // The answers to the shell's questions about the terminal.
                        Event::PtyWrite(text) => self.emulator.write(text.into_bytes()),
                        Event::Title(title) => {
                            let message =
                                title_report(&title).and_then(|uri| wsl::parse_report(&uri, TOKEN));
                            if let Some(Message::Report(report)) = message
                                && wanted(&report)
                            {
                                found = Some(report);
                            }
                            self.titles.push(title);
                            quiet = Instant::now();
                        }
                        _ => {}
                    }
                }
                if quiet.elapsed() > Duration::from_millis(600)
                    && let Some(report) = found.take()
                {
                    let last = self.titles.last().unwrap();
                    assert!(
                        report.directory.is_none() || last.starts_with("lcmd"),
                        "not the last title: {last}"
                    );
                    return report;
                }
                assert!(Instant::now() < deadline, "titles: {:?}", self.titles);
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Takes in the titles until the shell has been quiet for a while.
        fn settle(&mut self) {
            let deadline = Instant::now() + PATIENCE;
            let mut quiet = Instant::now();
            let before = self.titles.len();
            while self.titles.len() == before || quiet.elapsed() < Duration::from_secs(1) {
                while let Ok(event) = self.events.try_recv() {
                    match event {
                        Event::PtyWrite(text) => self.emulator.write(text.into_bytes()),
                        Event::Title(title) => {
                            self.titles.push(title);
                            quiet = Instant::now();
                        }
                        _ => {}
                    }
                }
                assert!(Instant::now() < deadline, "titles: {:?}", self.titles);
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn send(&self, input: &str) {
            self.emulator.write(input.as_bytes().to_vec());
        }
    }

    fn installed(shell: &str) -> Option<String> {
        ["/usr/bin", "/bin"]
            .iter()
            .map(|folder| format!("{folder}/{shell}"))
            .find(|path| Path::new(path).exists())
    }

    fn follows(name: &str, kind: ShellKind, startup: &[(&str, &str)]) {
        let Some(shell) = installed(name) else {
            eprintln!("Skipping {name}: not installed");
            return;
        };
        let distro = Distro::new(name, &shell);
        // Each file the shell reads at its start also writes down what it
        // passes on to programs, with everything assigned marked for export.
        for (number, (file, text)) in startup.iter().enumerate() {
            let export = match name {
                "bash" => "set -a\n",
                "zsh" => "setopt allexport\n",
                _ => "",
            };
            let text = format!("{export}env >\"$HOME/env-{number}\"\n{text}");
            distro.write(file, &text);
        }
        let start = distro.drive.join("a b");
        let inside = distro.mount.join("a b");
        let mut shell = distro.spawn(&start);
        let first = shell.report(|report| report.directory.is_some());
        assert_eq!(first.directory.as_deref(), inside.to_str());
        assert_eq!(first.shell, name);
        // What carried the integration is gone once it is read.
        let left: Vec<_> = std::fs::read_dir(distro.root.join("tmp"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("lcmd."))
            })
            .collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(
            first.mounts.to_windows("Test", inside.to_str().unwrap()),
            start.to_str().map(str::to_owned)
        );
        // The typed `cd` of a panel.
        let target = inside.join("it's \"q\"");
        shell.send(&cd_input(target.to_str().unwrap(), kind, true, 1, 0));
        let there = shell.report(|report| report.ack == Some(1));
        assert_eq!(there.directory.as_deref(), target.to_str());
        // A `cd` of the user, and the status of commands.
        shell.send("cd ..\n");
        let back = shell.report(|report| report.directory.as_deref() == inside.to_str());
        assert_eq!(back.status, Some(0));
        shell.send("false\n");
        assert_eq!(shell.report(|report| report.status == Some(1)).ack, Some(1));
        let busy = shell.titles.len();
        shell.send("sleep 1; echo $PATH >path-out\n");
        shell.report(|report| report.status == Some(0));
        assert!(
            shell.titles[busy..]
                .iter()
                .any(|title| *title == format!("lcmd:wsl:{TOKEN}:#lcmd-busy")),
            "{:?}",
            &shell.titles[busy..]
        );
        // A command that reads a line stays busy while it waits: what is
        // typed into it then is its input.
        let waiting = shell.titles.len();
        shell.send("read x\n");
        shell.settle();
        let titles = &shell.titles[waiting..];
        assert!(!titles.is_empty(), "no busy report");
        for title in titles {
            let message = title_report(title).and_then(|uri| wsl::parse_report(&uri, TOKEN));
            assert!(
                !matches!(message, Some(Message::Report(_))),
                "a prompt was reported while a command runs: {titles:?}"
            );
        }
        shell.send("hi\n");
        shell.report(|report| report.status == Some(0));
        // The login files were read.
        let path = std::fs::read_to_string(start.join("path-out")).unwrap();
        assert!(path.contains(".local/bin"), "{path}");
        // The token is in no program's environment, at the prompt or at the
        // start.
        shell.send("false\n");
        shell.report(|report| report.status == Some(1));
        shell.send("env >env-prompt; echo $PS1 >ps1-out\n");
        shell.report(|report| report.status == Some(0));
        let mut seen = vec![start.join("env-prompt")];
        seen.extend((0..startup.len()).map(|number| distro.home.join(format!("env-{number}"))));
        let mut read = 0;
        for file in seen {
            let Ok(env) = std::fs::read_to_string(&file) else {
                continue;
            };
            read += 1;
            assert!(env.contains("HOME="), "{}", file.display());
            assert!(!env.contains(TOKEN), "{}: {env}", file.display());
            for name in ["LCMD_TOKEN=", "__lcmd_token="] {
                let set = env.lines().any(|line| line.starts_with(name));
                assert!(!set, "{}: {env}", file.display());
            }
        }
        assert!(read > 1, "no login file ran");
        if name == "zsh" {
            let prompt = std::fs::read_to_string(start.join("ps1-out")).unwrap();
            assert!(!prompt.contains(TOKEN), "{prompt}");
        }
    }

    #[test]
    fn bash_of_a_distribution_follows_and_reads_its_login_files_once() {
        let profile = "PATH=\"$HOME/.local/bin:$PATH\"\n\
                       if [ -f \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n";
        // A title of the user's own, and a hook that rebuilds the prompt.
        let rc = "echo read >>\"$HOME/rc-count\"\n\
                  PS1='\\[\\e]0;mine\\a\\]$ '\n\
                  PROMPT_COMMAND='PS1=\"\\[\\e]0;rebuilt\\a\\]$ \"'\n";
        follows(
            "bash",
            ShellKind::Bash,
            &[(".profile", profile), (".bashrc", rc)],
        );
    }

    #[test]
    fn bash_reads_bashrc_once() {
        let Some(bash) = installed("bash") else {
            return;
        };
        let count = |name: &str, profile: Option<&str>| {
            let distro = Distro::new(name, &bash);
            if let Some(profile) = profile {
                distro.write(".profile", profile);
            }
            distro.write(".bashrc", "echo read >>\"$HOME/rc-count\"\n");
            let mut shell = distro.spawn(&distro.drive);
            shell.report(|report| report.directory.is_some());
            std::fs::read_to_string(distro.home.join("rc-count"))
                .unwrap()
                .lines()
                .count()
        };
        assert_eq!(count("once-profile", Some(". \"$HOME/.bashrc\"\n")), 1);
        assert_eq!(count("once-other", Some("# .bashrc is not read here\n")), 1);
        assert_eq!(count("once-none", None), 1);
    }

    #[test]
    fn zsh_of_a_distribution_follows() {
        follows(
            "zsh",
            ShellKind::Zsh,
            &[
                (
                    ".zprofile",
                    "path=($HOME/.local/bin $path)\n\
                     : >\"$LCMD_ZSH_DIR/.zcompdump\"\n",
                ),
                (".zshrc", "precmd() { PROMPT=$'%{\\e]0;rebuilt\\a%}$ ' }\n"),
            ],
        );
    }

    #[test]
    fn fish_of_a_distribution_follows() {
        follows(
            "fish",
            ShellKind::Fish,
            &[(
                ".config/fish/config.fish",
                "if status is-login; set -gx PATH $HOME/.local/bin $PATH; end\n\
                 function fish_title; echo mine; end\n",
            )],
        );
    }

    #[test]
    fn another_shell_says_what_it_has_mounted() {
        let distro = Distro::new("other", "/bin/sh");
        let mut shell = distro.spawn(&distro.drive);
        let hello = shell.report(|_| true);
        assert_eq!((hello.directory, hello.shell.as_str()), (None, "other"));
        assert_eq!(
            hello
                .mounts
                .to_linux("Test", distro.drive.to_str().unwrap()),
            distro.mount.to_str().map(str::to_owned)
        );
    }
}
