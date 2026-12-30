//! Non-invasive integration for the embedded terminal's shell.
//!
//! fish, bash and zsh are recognized by the executable name. Without user
//! arguments, the shell is started so that it
//! - reports its working directory with OSC 7 at every prompt (and, in fish,
//!   on every `cd`), which the terminal uses to follow the shell;
//! - changes directory on `SIGUSR1` (fish and zsh): the handler reads
//!   `SEQ\0DIR\0` from the file named by `$LCMD_CWD_FILE`, changes directory
//!   and redraws the prompt in place, so following the panels echoes nothing
//!   and keeps text typed at the prompt;
//! - defines `__lcmd_cd SEQ ROWS DIR` for bash and as a fallback: a quiet
//!   typed `cd` that erases its own echoed command line (ROWS lines plus the
//!   extra lines of a multi-line bash prompt);
//! - acknowledges both: OSC 7 reports carry `#lcmd-ack=SEQ` (0 before the
//!   first request), telling the terminal which of its `cd`s the shell has
//!   executed even when VTE coalesces reports;
//! - marks the start of every command with an OSC 7 report whose fragment is
//!   `#lcmd-busy` (bash `PS0`, zsh `preexec`, fish `fish_preexec`), and its end
//!   with the next prompt report: the terminal knows a command runs even when
//!   the shell process itself is still the foreground process, as after `exec`;
//! - appends the exit status of the command that ended to the prompt report
//!   (`#lcmd-ack=SEQ&lcmd-status=N`; bash, zsh, fish and PowerShell), which
//!   tells the command line whether a command it ran failed;
//! - for fish only, skips the greeting (`fish_greeting`).
//!
//! The reports carry no host name (`file:///path`): they always come from the
//! local shell, and a host name is not always a valid URI host (a name starting
//! with a digit or containing `_` is dropped by some VTE versions), so a
//! machine named like `3d-printer` could otherwise never be followed.
//!
//! On Windows, PowerShell (`pwsh`, `powershell`) and cmd are recognized too.
//! PowerShell gets a prompt wrapper (run after the profile, passed as an
//! encoded command, so no script file and no execution policy is involved)
//! that reports the directory, defines `__lcmd_cd` and keeps `$?` and
//! `$LASTEXITCODE` for the user's own prompt; cmd gets a `PROMPT` that reports
//! `$P`. Neither has a hook before a command runs: the terminal treats a
//! command as running from the user's Enter to the next prompt report.
//!
//! The reports travel in OSC 7 sequences (VTE) or, for the built-in terminal,
//! in window titles ([`Reports`]).
//!
//! The user's configuration files are read as usual and never modified:
//! fish gets `--init-command`, which runs after `config.fish`; bash gets an
//! `--rcfile` that sources `~/.bashrc` first; zsh gets a `ZDOTDIR` shim that
//! sources the user's `.zshenv` and `.zshrc` and restores `ZDOTDIR`. The bash
//! and zsh files are written to a private directory below
//! `$XDG_RUNTIME_DIR`. If they cannot be written, the shell starts without
//! integration. bash and zsh print no greeting of their own; a message of the
//! day is only shown by login shells, and the terminal does not start one.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Shell family, by executable name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    Fish,
    Bash,
    Zsh,
    PowerShell,
    Cmd,
    Other,
}

impl ShellKind {
    #[must_use]
    pub fn detect(program: &str) -> Self {
        let name = program
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(program)
            .trim_start_matches('-')
            .to_ascii_lowercase();
        match name.strip_suffix(".exe").unwrap_or(&name) {
            "fish" => Self::Fish,
            "bash" => Self::Bash,
            "zsh" => Self::Zsh,
            "pwsh" | "powershell" => Self::PowerShell,
            "cmd" => Self::Cmd,
            _ => Self::Other,
        }
    }

    /// Shells whose integration cannot mark the start of a command: the
    /// terminal watches the user's Enter instead.
    #[must_use]
    pub fn tracks_submit(self) -> bool {
        matches!(self, Self::PowerShell | Self::Cmd)
    }
}

/// How the integration's reports reach the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reports {
    /// OSC 7 (`ESC ] 7 ; file://...`), which VTE parses.
    Osc7,
    /// Window titles `lcmd:file://...`: the built-in emulator passes titles
    /// to the application and drops OSC 7.
    Title,
}

impl Reports {
    /// `script` with its OSC 7 reports written the way this channel needs.
    pub(crate) fn apply(self, script: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Osc7 => Cow::Borrowed(script),
            Self::Title => Cow::Owned(script.replace("\\e]7;file:", "\\e]2;lcmd:file:")),
        }
    }
}

/// How to start a shell: arguments, extra environment and integration state.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub kind: ShellKind,
    /// Whether `__lcmd_cd` and OSC 7 reporting are installed.
    pub integrated: bool,
    /// The `$LCMD_CWD_FILE` of a shell that changes directory on `SIGUSR1`.
    pub sync_file: Option<PathBuf>,
}

pub(crate) const FISH_INIT: &str = r##"function fish_greeting; end
set -g __lcmd_ack 0
function __lcmd_sync --on-signal SIGUSR1
    test -r "$LCMD_CWD_FILE"; or return
    set -l seq
    set -l dir
    begin
        read -z seq
        read -z dir
    end <$LCMD_CWD_FILE
    set -g __lcmd_ack $seq
    builtin cd -- $dir
    __fish_update_cwd_osc
    status is-interactive; and commandline -f repaint
end
function __fish_update_cwd_osc --on-variable PWD --on-event fish_prompt
    set -l ack
    set -q __lcmd_ack; and set ack "#lcmd-ack=$__lcmd_ack"
    # The status of the command that ended: reported with the prompt only.
    set -q __lcmd_status; and test -n "$ack"; and set ack "$ack&lcmd-status=$__lcmd_status"
    set -e __lcmd_status
    printf '\e]7;file://%s%s\a' (string escape --style=url -- $PWD) "$ack"
end
function __lcmd_postexec --on-event fish_postexec
    set -g __lcmd_status $status
end
function __lcmd_busy --on-event fish_preexec
    printf '\e]7;file:///#lcmd-busy\a'
end
function __lcmd_cd --argument-names seq rows dir
    set -g __lcmd_ack $seq
    builtin cd -- $dir; or return
    if test $rows -gt 0 2>/dev/null
        printf '\e[%sA\r\e[J' $rows
    end
    return 0
end
"##;

pub(crate) const BASH_RC: &str = r#"# Generated by lcmd for its embedded terminal; recreated at start.
if [ -f ~/.bashrc ]; then . ~/.bashrc; fi
__lcmd_prompt_status() {
    # First in PROMPT_COMMAND, so `$?` is the status of the command that ended;
    # it is returned again for the user's hooks and prompt.
    __lcmd_s=$?
    return "$__lcmd_s"
}
__lcmd_prompt_command() {
    # Last, so that this report is the one the terminal keeps: other hooks,
    # such as VTE's own (/etc/profile.d/vte.sh), report the folder too.
    __lcmd_osc7 "$__lcmd_s"
    return "$__lcmd_s"
}
__lcmd_osc7() {
    local LC_ALL=C __lcmd_path=$PWD __lcmd_url= __lcmd_char __lcmd_index
    local __lcmd_status=${1:+&lcmd-status=$1}
    for ((__lcmd_index = 0; __lcmd_index < ${#__lcmd_path}; __lcmd_index++)); do
        __lcmd_char=${__lcmd_path:__lcmd_index:1}
        case $__lcmd_char in
            [A-Za-z0-9/._~-]) __lcmd_url+=$__lcmd_char ;;
            *) printf -v __lcmd_char '%%%02X' "'$__lcmd_char"; __lcmd_url+=$__lcmd_char ;;
        esac
    done
    printf '\e]7;file://%s%s\a' "$__lcmd_url" "${__lcmd_ack:+#lcmd-ack=$__lcmd_ack$__lcmd_status}"
}
__lcmd_ack=0
# PS0 is printed after a command line is accepted and before it runs (bash 4.4+).
PS0='\e]7;file:///#lcmd-busy\a'"${PS0-}"
__lcmd_cd() {
    local __lcmd_rows=$2 __lcmd_prompt=
    __lcmd_ack=$1
    # Lines of a multi-line prompt above the command line (bash 4.4+).
    eval '__lcmd_prompt=${PS1@P}' 2>/dev/null
    __lcmd_prompt=${__lcmd_prompt//[!$'\n']/}
    builtin cd -- "$3" || return
    if [ "$__lcmd_rows" -gt 0 ] 2>/dev/null; then
        printf '\e[%sA\r\e[J' "$((__lcmd_rows + ${#__lcmd_prompt}))"
    fi
    return 0
}
if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
    PROMPT_COMMAND=(__lcmd_prompt_status "${PROMPT_COMMAND[@]}" __lcmd_prompt_command)
else
    # Lines, not `;`: the user's value may end in one.
    __lcmd_nl=$'\n'
    PROMPT_COMMAND="__lcmd_prompt_status$__lcmd_nl${PROMPT_COMMAND:+$PROMPT_COMMAND$__lcmd_nl}__lcmd_prompt_command"
    unset __lcmd_nl
fi
"#;

pub(crate) const ZSH_ENV: &str = r"# Generated by lcmd for its embedded terminal; recreated at start.
__lcmd_shim_dir=$ZDOTDIR
if [[ -n ${LCMD_USER_ZDOTDIR+set} ]]; then
    ZDOTDIR=$LCMD_USER_ZDOTDIR
else
    unset ZDOTDIR
fi
unset LCMD_USER_ZDOTDIR
if [[ -f ${ZDOTDIR:-$HOME}/.zshenv ]]; then source ${ZDOTDIR:-$HOME}/.zshenv; fi
__lcmd_user_zdotdir=${ZDOTDIR-__lcmd_unset}
ZDOTDIR=$__lcmd_shim_dir
unset __lcmd_shim_dir
";

pub(crate) const ZSH_RC: &str = r#"# Generated by lcmd for its embedded terminal; recreated at start.
if [[ $__lcmd_user_zdotdir == __lcmd_unset ]]; then
    unset ZDOTDIR
else
    ZDOTDIR=$__lcmd_user_zdotdir
fi
unset __lcmd_user_zdotdir
if [[ -f ${ZDOTDIR:-$HOME}/.zshrc ]]; then source ${ZDOTDIR:-$HOME}/.zshrc; fi
__lcmd_status() {
    # First in precmd_functions, so `$?` is the status of the command that ended;
    # it is returned again for the user's hooks and prompt.
    typeset -g __lcmd_s=$?
    return $__lcmd_s
}
__lcmd_precmd() {
    # Last, so that this report is the one the terminal keeps: other hooks,
    # such as VTE's own (/etc/profile.d/vte.sh), report the folder too.
    __lcmd_osc7 $__lcmd_s
    return $__lcmd_s
}
__lcmd_osc7() {
    emulate -L zsh
    local LC_ALL=C lcmd_path=$PWD lcmd_url= lcmd_char lcmd_index
    local lcmd_status=${1:+&lcmd-status=$1}
    for (( lcmd_index = 1; lcmd_index <= ${#lcmd_path}; lcmd_index++ )); do
        lcmd_char=$lcmd_path[lcmd_index]
        if [[ $lcmd_char == [A-Za-z0-9/._~-] ]]; then
            lcmd_url+=$lcmd_char
        else
            printf -v lcmd_char '%%%02X' "'$lcmd_char"
            lcmd_url+=$lcmd_char
        fi
    done
    printf '\e]7;file://%s%s\a' "$lcmd_url" "${__lcmd_ack:+#lcmd-ack=$__lcmd_ack$lcmd_status}"
}
typeset -g __lcmd_ack=0
__lcmd_cd() {
    typeset -g __lcmd_ack=$1
    builtin cd -- "$3" || return
    if [[ $2 == <1-> ]]; then printf '\e[%sA\r\e[J' "$2"; fi
    return 0
}
TRAPUSR1() {
    [[ -r $LCMD_CWD_FILE ]] || return 0
    local lcmd_seq lcmd_dir
    { IFS= read -r -d '' lcmd_seq; IFS= read -r -d '' lcmd_dir } < $LCMD_CWD_FILE
    typeset -g __lcmd_ack=$lcmd_seq
    builtin cd -- "$lcmd_dir"
    __lcmd_osc7
    zle && zle reset-prompt
    return 0
}
__lcmd_busy() { printf '\e]7;file:///#lcmd-busy\a'; }
typeset -ga precmd_functions preexec_functions
precmd_functions=(__lcmd_status $precmd_functions __lcmd_precmd)
preexec_functions+=(__lcmd_busy)
"#;

const POWERSHELL_INIT: &str = r#"$global:__lcmd_ack = 0
$global:__lcmd_count = 0
function global:__lcmd_report {
    param([int]$status = -1)
    if ($PWD.Provider.Name -ne 'FileSystem') { return }
    $path = $PWD.ProviderPath -replace '\\', '/'
    $encoded = ($path -split '/' | ForEach-Object { [uri]::EscapeDataString($_) }) -join '/'
    $encoded = $encoded -replace '^([A-Za-z])%3A', '$1:'
    $esc = [char]27
    $bel = [char]7
    # ConPTY forwards a title only when it changes: the count makes every report new.
    $global:__lcmd_count++
    $statusPart = if ($status -ge 0) { "&lcmd-status=$status" } else { '' }
    [Console]::Write("$esc]2;lcmd$($global:__lcmd_count):file:///$encoded#lcmd-ack=$($global:__lcmd_ack)$statusPart$bel")
}
$global:__lcmd_user_prompt = $function:prompt
function global:prompt {
    $lcmdSuccess = $global:?
    $lcmdExit = $global:LASTEXITCODE
    # 0 after a success; the exit code of a failed native program, else 1.
    __lcmd_report $(if ($lcmdSuccess) { 0 } elseif ($lcmdExit -is [int] -and $lcmdExit -ne 0) { $lcmdExit } else { 1 })
    $global:LASTEXITCODE = $lcmdExit
    if (-not $lcmdSuccess) { Write-Error 'lcmd' -ErrorAction Ignore }
    if ($global:__lcmd_user_prompt) { & $global:__lcmd_user_prompt } else { "PS $($PWD.Path)> " }
}
function global:__lcmd_cd {
    param([long]$seq, [int]$rows, [string]$dir)
    $global:__lcmd_ack = $seq
    Set-Location -LiteralPath $dir
    if (-not $?) { return }
    if ($rows -gt 0) {
        $esc = [char]27
        [Console]::Write("$esc[${rows}A`r$esc[J")
    }
}
try {
    $global:__lcmd_history_handler = (Get-PSReadLineOption).AddToHistoryHandler
    Set-PSReadLineOption -AddToHistoryHandler {
        param($line)
        if ($line.TrimStart().StartsWith('__lcmd_cd ')) {
            return [Microsoft.PowerShell.AddToHistoryOption]::SkipAdding
        }
        if ($global:__lcmd_history_handler) { return & $global:__lcmd_history_handler $line }
        return [Microsoft.PowerShell.AddToHistoryOption]::MemoryAndFile
    }
} catch {}
# Set-Location leaves the process where it was started, which on Windows keeps
# that folder from being renamed: move it out of the way, as in a window opened
# from the Start menu.
if ($env:OS -eq 'Windows_NT') {
    try { [Environment]::CurrentDirectory = [Environment]::GetFolderPath('UserProfile') } catch {}
}
"#;

/// Prepare the shell launch. `argv[0]` is the shell; integration is only
/// added when no user arguments follow it.
#[must_use]
pub fn prepare(argv: Vec<String>, reports: Reports) -> Launch {
    let kind = ShellKind::detect(&argv[0]);
    let plain = |argv| Launch {
        argv,
        env: Vec::new(),
        kind,
        integrated: false,
        sync_file: None,
    };
    // The POSIX shell scripts are written for Unix paths and a private
    // runtime directory: other shells on Windows (Git Bash, ...) start plain.
    if argv.len() != 1
        || (cfg!(windows) && matches!(kind, ShellKind::Fish | ShellKind::Bash | ShellKind::Zsh))
    {
        return plain(argv);
    }
    match kind {
        ShellKind::PowerShell => Launch {
            argv: vec![
                argv[0].clone(),
                "-NoLogo".into(),
                "-NoExit".into(),
                "-EncodedCommand".into(),
                encoded_command(POWERSHELL_INIT),
            ],
            env: Vec::new(),
            kind,
            integrated: true,
            sync_file: None,
        },
        ShellKind::Cmd => Launch {
            env: vec![format!(
                "PROMPT={}",
                cmd_prompt(std::env::var("PROMPT").ok().as_deref())
            )],
            argv,
            kind,
            integrated: true,
            sync_file: None,
        },
        ShellKind::Fish => {
            let sync_file = sync_file();
            Launch {
                argv: vec![
                    argv[0].clone(),
                    "--init-command".into(),
                    reports.apply(FISH_INIT).into_owned(),
                ],
                env: vec![format!("LCMD_CWD_FILE={}", path_text(&sync_file))],
                kind,
                integrated: true,
                sync_file: Some(sync_file),
            }
        }
        ShellKind::Bash => match write_files(&[("bashrc", &reports.apply(BASH_RC))]) {
            Ok(directory) => Launch {
                argv: vec![
                    argv[0].clone(),
                    "--rcfile".into(),
                    path_text(&directory.join("bashrc")),
                    "-i".into(),
                ],
                env: Vec::new(),
                kind,
                integrated: true,
                sync_file: None,
            },
            Err(error) => {
                eprintln!("Terminal shell integration unavailable: {error}");
                plain(argv)
            }
        },
        ShellKind::Zsh => match write_files(&[
            ("zsh/.zshenv", ZSH_ENV),
            ("zsh/.zshrc", &reports.apply(ZSH_RC)),
        ]) {
            Ok(directory) => {
                let sync_file = sync_file();
                let mut env = vec![
                    format!("ZDOTDIR={}", path_text(&directory.join("zsh"))),
                    format!("LCMD_CWD_FILE={}", path_text(&sync_file)),
                ];
                if let Some(user) =
                    std::env::var_os("ZDOTDIR").and_then(|dir| dir.into_string().ok())
                {
                    env.push(format!("LCMD_USER_ZDOTDIR={user}"));
                }
                Launch {
                    argv,
                    env,
                    kind,
                    integrated: true,
                    sync_file: Some(sync_file),
                }
            }
            Err(error) => {
                eprintln!("Terminal shell integration unavailable: {error}");
                plain(argv)
            }
        },
        ShellKind::Other => plain(argv),
    }
}

/// The base64 text of `script` in UTF-16LE: what `-EncodedCommand` takes.
fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script
        .replace("\r\n", "\n")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    glib::base64_encode(&bytes).to_string()
}

/// The `PROMPT` that reports `$P` (the current drive and directory) in a
/// window title before the user's prompt (`user`, or cmd's default `$P$G`).
/// `$T` (the time with hundredths) after a `|` makes the title new each time:
/// `ConPTY` forwards a title only when it changes.
fn cmd_prompt(user: Option<&str>) -> String {
    let user = user.filter(|prompt| !prompt.is_empty()).unwrap_or("$P$G");
    format!("$E]2;lcmd-path:$P|$T$E\\{user}")
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A per-terminal request file; the directory is created on demand and
/// files left by processes that no longer run are removed.
fn sync_file() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let directory = integration_directory();
    let _ = private_directory(&directory);
    for entry in std::fs::read_dir(&directory)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let owner = name
            .to_str()
            .and_then(|name| name.strip_prefix("cwd-"))
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok());
        if owner.is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    directory.join(format!(
        "cwd-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Creates `path` (and its parents) readable by the owner only where the
/// platform has such modes.
fn private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn integration_directory() -> PathBuf {
    glib::user_runtime_dir().join("lcmd-shell-integration")
}

fn write_files(files: &[(&str, &str)]) -> std::io::Result<PathBuf> {
    let directory = integration_directory();
    for (name, content) in files {
        let path = directory.join(name);
        if let Some(parent) = path.parent() {
            private_directory(parent)?;
        }
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            let temporary = path.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&temporary, content)?;
            std::fs::rename(&temporary, &path)?;
        }
    }
    Ok(directory)
}

/// Quote `text` as one literal word for `kind`.
#[must_use]
pub fn quote(text: &str, kind: ShellKind) -> String {
    match kind {
        // fish also treats a backslash as an escape inside single quotes.
        ShellKind::Fish => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'")),
        // PowerShell takes the typographic single quotes for quotes too; each
        // is written twice.
        ShellKind::PowerShell => {
            let mut quoted = String::with_capacity(text.len() + 2);
            quoted.push('\'');
            for c in text.chars() {
                quoted.push(c);
                if is_powershell_quote(c) {
                    quoted.push(c);
                }
            }
            quoted.push('\'');
            quoted
        }
        ShellKind::Cmd => format!("\"{text}\""),
        _ => format!("'{}'", text.replace('\'', "'\\''")),
    }
}

/// The characters that open or close a single-quoted PowerShell string.
fn is_powershell_quote(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}')
}

/// Whether `directory` can be written as one word for the shell `kind`
/// without it being interpreted: nothing the keyboard would act on, and for
/// cmd nothing it expands inside quotes (`%`).
#[must_use]
pub fn directory_is_quotable(directory: &str, kind: ShellKind) -> bool {
    match kind {
        ShellKind::PowerShell => !directory.chars().any(char::is_control),
        ShellKind::Cmd => !directory
            .chars()
            .any(|c| c.is_control() || c == '%' || c == '"'),
        _ => true,
    }
}

/// Keys that delete the text typed at a Windows console prompt: Ctrl+End
/// (to the end of the line), then Ctrl+Home (to its start). They work in
/// `PSReadLine` and in the console's own line editor.
const WINDOWS_CLEAR_LINE: &str = "\x1b[1;5F\x1b[1;5H";

/// Input that changes the shell's directory to the absolute `directory`.
///
/// Ctrl+E Ctrl+U first discard any text already typed at the prompt; the
/// leading space keeps the command out of history in fish and in bash/zsh
/// configured to ignore space-prefixed commands. With integration, `seq` is
/// acknowledged in later OSC 7 reports and `rows` lines of echoed prompt and
/// command are erased after a successful `cd`. PowerShell and cmd clear the
/// line with the keys of their line editors and end it with Enter (CR).
#[must_use]
pub fn cd_input(directory: &str, kind: ShellKind, integrated: bool, seq: u64, rows: u32) -> String {
    let quoted = quote(directory, kind);
    match kind {
        ShellKind::PowerShell if integrated => {
            format!("{WINDOWS_CLEAR_LINE} __lcmd_cd {seq} {rows} {quoted}\r")
        }
        ShellKind::PowerShell => {
            format!("{WINDOWS_CLEAR_LINE}Set-Location -LiteralPath {quoted}\r")
        }
        ShellKind::Cmd => format!("{WINDOWS_CLEAR_LINE}cd /d {quoted}\r"),
        _ if integrated => format!("\x05\x15 __lcmd_cd {seq} {rows} {quoted}\n"),
        // Absolute paths avoid option parsing and CDPATH lookup.
        _ => format!("\x05\x15 cd {quoted}\n"),
    }
}

/// Lines occupied by a command echoed at `column` in a `columns`-wide
/// terminal: the line erased by `__lcmd_cd`, counting the prompt line.
#[must_use]
pub fn echo_rows(column: i64, command: &str, columns: i64) -> u32 {
    if columns <= 0 || column < 0 {
        return 0;
    }
    let width = i64::try_from(
        command
            .trim_start_matches(['\x05', '\x15'])
            .trim_start_matches(WINDOWS_CLEAR_LINE)
            .trim_end()
            .chars()
            .count(),
    )
    .unwrap_or(i64::MAX);
    u32::try_from(column.saturating_add(width) / columns + 1).unwrap_or(0)
}

/// A report of the shell integration, from an OSC 7 URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// A command was accepted and starts running.
    Busy,
    /// The prompt is shown in a local directory, with the `cd` acknowledgement
    /// and, when the prompt follows a command, its exit status.
    Prompt(PathBuf, Option<u64>, Option<i32>),
}

/// Interpret an OSC 7 URI: the busy marker, or a report of a local directory.
/// Reports of other hosts (e.g. an `ssh` session) give `None`.
#[must_use]
pub fn parse_report(uri: &str, local_hosts: &[String]) -> Option<Report> {
    if uri
        .split_once('#')
        .is_some_and(|(_, fragment)| fragment == "lcmd-busy")
    {
        return Some(Report::Busy);
    }
    directory_report(uri, local_hosts)
        .map(|(path, ack)| Report::Prompt(path, ack, fragment_parameter(uri, "lcmd-status")))
}

/// The number after `key=` in the `&`-separated parameters of the URI's
/// fragment (`#lcmd-ack=3&lcmd-status=1`).
fn fragment_parameter<T: std::str::FromStr>(uri: &str, key: &str) -> Option<T> {
    let (_, fragment) = uri.split_once('#')?;
    fragment
        .split('&')
        .find_map(|parameter| parameter.strip_prefix(key)?.strip_prefix('='))
        .and_then(|value| value.parse().ok())
}

/// Local directory and `cd` acknowledgement from an OSC 7
/// `file://host/path[#lcmd-ack=SEQ[&lcmd-status=N]]` URI, if `host` is this machine (empty,
/// `localhost` or one of `local_hosts`).
#[must_use]
pub fn directory_report(uri: &str, local_hosts: &[String]) -> Option<(PathBuf, Option<u64>)> {
    let ack = fragment_parameter(uri, "lcmd-ack");
    let uri = uri.split_once('#').map_or(uri, |(uri, _)| uri);
    Some((directory_from_uri(uri, local_hosts)?, ack))
}

/// Local directory from an OSC 7 `file://host/path` URI, if `host` is this
/// machine (empty, `localhost` or one of `local_hosts`). On Windows only a
/// folder on a drive letter: a report is terminal output, which anything can
/// write, and looking at a path that names a server would contact it.
#[must_use]
pub fn directory_from_uri(uri: &str, local_hosts: &[String]) -> Option<PathBuf> {
    directory_from_uri_on(uri, local_hosts, cfg!(windows))
}

fn directory_from_uri_on(uri: &str, local_hosts: &[String], windows: bool) -> Option<PathBuf> {
    // The host is compared here and kept away from GLib, which rejects names a
    // machine can have, such as ones starting with a digit or containing `_`.
    let authority = uri
        .split_at_checked("file://".len())
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("file://"));
    let (host, uri) = match authority {
        Some((_, rest)) => {
            let (host, path) = rest.split_at(rest.find('/')?);
            (host, Cow::Owned(format!("file://{path}")))
        }
        None => ("", Cow::Borrowed(uri)),
    };
    let local = host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || local_hosts
            .iter()
            .any(|local| local.eq_ignore_ascii_case(host));
    if !local {
        return None;
    }
    // A drive letter path (`/C:/dir`), as PowerShell and cmd report it.
    if let Some(path) = uri
        .strip_prefix("file://")
        .and_then(percent_decode)
        .and_then(|path| windows_drive_path(&path))
    {
        return windows.then(|| PathBuf::from(path));
    }
    // `\\host\share`, `\\.\pipe` and the like. No integration reports one.
    if windows {
        return None;
    }
    let (path, _) = glib::filename_from_uri(&uri).ok()?;
    path.is_absolute().then_some(path)
}

/// `/C:/dir/sub` (a URI path) as the Windows path `C:\dir\sub`.
#[must_use]
pub fn windows_drive_path(uri_path: &str) -> Option<String> {
    let rest = uri_path.strip_prefix('/')?;
    let mut characters = rest.chars();
    let drive = characters.next().filter(char::is_ascii_alphabetic)?;
    if characters.next()? != ':' {
        return None;
    }
    let tail = characters.as_str();
    if !(tail.is_empty() || tail.starts_with('/')) {
        return None;
    }
    let tail = tail.replace('/', "\\");
    Some(format!(
        "{}:{}",
        drive.to_ascii_uppercase(),
        if tail.is_empty() { "\\" } else { &tail }
    ))
}

/// A `file:///C:/dir` URI for the Windows path `C:\dir` (drive letter paths
/// only), with everything but unreserved characters percent-encoded.
#[must_use]
pub fn uri_from_windows_path(path: &str) -> Option<String> {
    let mut characters = path.chars();
    let drive = characters.next().filter(char::is_ascii_alphabetic)?;
    if characters.next()? != ':' {
        return None;
    }
    let tail = characters.as_str();
    if !(tail.is_empty() || tail.starts_with(['\\', '/'])) {
        return None;
    }
    let mut uri = format!("file:///{}:", drive.to_ascii_uppercase());
    for component in tail.split(['\\', '/']).filter(|part| !part.is_empty()) {
        uri.push('/');
        for byte in component.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                uri.push(char::from(byte));
            } else {
                let _ = write!(uri, "%{byte:02X}");
            }
        }
    }
    if tail.is_empty() || tail.chars().all(|c| c == '\\' || c == '/') {
        uri.push('/');
    }
    Some(uri)
}

/// `text` with its `%XX` escapes decoded (UTF-8).
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Names under which this machine may report itself in OSC 7.
#[must_use]
pub fn local_hosts() -> Vec<String> {
    let full = glib::host_name().to_string();
    let short = full.split('.').next().unwrap_or_default().to_owned();
    vec![full, short]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::process::Command;

    #[cfg(unix)]
    fn no_config(shell: &str) -> &'static [&'static str] {
        if shell == "fish" {
            &["--no-config"]
        } else {
            &[]
        }
    }

    #[test]
    fn detects_shells_by_name() {
        assert_eq!(ShellKind::detect("/usr/bin/fish"), ShellKind::Fish);
        assert_eq!(ShellKind::detect("-bash"), ShellKind::Bash);
        assert_eq!(ShellKind::detect("zsh"), ShellKind::Zsh);
        assert_eq!(ShellKind::detect("/bin/sh"), ShellKind::Other);
        assert_eq!(ShellKind::detect("/usr/bin/fishy"), ShellKind::Other);
    }

    #[test]
    fn integration_only_without_user_arguments() {
        let fish = prepare(vec!["/usr/bin/fish".into()], Reports::Osc7);
        // The POSIX integrations are for Unix only: Windows starts them plain.
        assert_eq!(fish.integrated, cfg!(unix));
        if cfg!(unix) {
            assert_eq!(fish.argv[1], "--init-command");
            assert!(fish.argv[2].contains("function fish_greeting; end"));
        }
        let custom = prepare(vec!["/usr/bin/fish".into(), "-l".into()], Reports::Osc7);
        assert!(!custom.integrated);
        assert_eq!(custom.argv, ["/usr/bin/fish", "-l"]);
        let other = prepare(vec!["/bin/sh".into()], Reports::Osc7);
        assert!(!other.integrated);
        assert_eq!(other.argv, ["/bin/sh"]);
    }

    // Runs the shells of Unix. On Windows, where lcmd does not integrate them, "bash" may be
    // the one of WSL or Git, which take other paths and arguments.
    #[cfg(unix)]
    #[test]
    fn quoting_is_literal_in_each_shell() {
        let values = [
            "simple",
            "two words",
            "it's",
            "back\\slash \\' mixed",
            "$HOME; `pwd` $(pwd) & | < > * ? ~",
            "line\nbreak",
            "zażółć",
        ];
        for (shell, kind) in [
            ("sh", ShellKind::Other),
            ("bash", ShellKind::Bash),
            ("zsh", ShellKind::Zsh),
            ("fish", ShellKind::Fish),
        ] {
            if Command::new(shell).arg("-c").arg("true").output().is_err() {
                eprintln!("Skipping {shell}: not installed");
                continue;
            }
            for value in values {
                let output = Command::new(shell)
                    .args(no_config(shell))
                    .args(["-c", &format!("printf '%s' {}", quote(value, kind))])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{shell}: {value}");
                assert_eq!(String::from_utf8(output.stdout).unwrap(), value, "{shell}");
            }
        }
    }

    #[test]
    fn cd_input_is_quiet_and_quoted() {
        assert_eq!(
            cd_input("/tmp/a'b", ShellKind::Bash, true, 7, 2),
            "\x05\x15 __lcmd_cd 7 2 '/tmp/a'\\''b'\n"
        );
        assert_eq!(
            cd_input("/tmp/a'b", ShellKind::Fish, false, 7, 1),
            "\x05\x15 cd '/tmp/a\\'b'\n"
        );
        assert_eq!(echo_rows(10, "\x05\x15 cd '/x'\n", 80), 1);
        assert_eq!(echo_rows(75, "\x05\x15 cd '/x'\n", 80), 2);
        assert_eq!(echo_rows(0, &"x".repeat(160), 80), 3);
        assert_eq!(echo_rows(0, "x", 0), 0);
    }

    /// `GLib` refuses these names as URI hosts, but machines can have them
    /// (container IDs, for one).
    // OSC 7 reports and SIGUSR1 come from the embedded terminal, which is Unix-only.
    #[cfg(unix)]
    #[test]
    fn osc7_accepts_local_hosts_glib_considers_invalid() {
        for host in ["1075b45c896e", "3d-lab", "build_box"] {
            let hosts = vec![host.to_owned()];
            assert_eq!(
                directory_report(&format!("file://{host}/tmp/a%20b#lcmd-ack=3"), &hosts),
                Some((PathBuf::from("/tmp/a b"), Some(3))),
                "{host}"
            );
            assert_eq!(
                directory_from_uri(&format!("file://{host}/tmp"), &["machine".to_owned()]),
                None,
                "{host} is not this machine"
            );
        }
    }

    // OSC 7 reports and SIGUSR1 come from the embedded terminal, which is Unix-only.
    #[cfg(unix)]
    #[test]
    fn osc7_uris_must_be_local_and_absolute() {
        let hosts = vec!["machine".to_owned()];
        assert_eq!(
            directory_from_uri("file:///tmp/a%20b", &hosts),
            Some(PathBuf::from("/tmp/a b"))
        );
        assert_eq!(
            directory_from_uri("file://machine/tmp/za%C5%BC", &hosts),
            Some(PathBuf::from("/tmp/zaż"))
        );
        assert_eq!(
            directory_from_uri("file://localhost/x", &hosts),
            Some(PathBuf::from("/x"))
        );
        assert_eq!(directory_from_uri("file://elsewhere/tmp", &hosts), None);
        assert_eq!(directory_from_uri("sftp://machine/tmp", &hosts), None);
        assert_eq!(directory_from_uri("not a uri", &hosts), None);
        assert_eq!(
            directory_report("file://machine/tmp/a%23b#lcmd-ack=12", &hosts),
            Some((PathBuf::from("/tmp/a#b"), Some(12)))
        );
        assert_eq!(
            directory_report("file:///tmp", &hosts),
            Some((PathBuf::from("/tmp"), None))
        );
        assert_eq!(
            directory_report("file://elsewhere/tmp#lcmd-ack=1", &hosts),
            None
        );
    }

    #[test]
    fn prompt_reports_carry_the_exit_status() {
        let hosts = vec!["box".to_owned()];
        // An absolute local folder on this platform: `/tmp`, or `C:\tmp` on Windows.
        let (base, folder, folder_a_b) = if cfg!(windows) {
            ("file:///C:/tmp", "file://box/C:/tmp/a%20b", "C:\\tmp\\a b")
        } else {
            ("file:///tmp", "file://box/tmp/a%20b", "/tmp/a b")
        };
        let status = |uri: &str| match parse_report(uri, &hosts) {
            Some(Report::Prompt(_, ack, status)) => Some((ack, status)),
            _ => None,
        };
        assert_eq!(
            status(&format!("{base}#lcmd-ack=4&lcmd-status=127")),
            Some((Some(4), Some(127)))
        );
        assert_eq!(
            status(&format!("{base}#lcmd-ack=0&lcmd-status=0")),
            Some((Some(0), Some(0)))
        );
        // Reports of older integrations and of `cd`s have no status.
        assert_eq!(status(&format!("{base}#lcmd-ack=4")), Some((Some(4), None)));
        assert_eq!(status(base), Some((None, None)));
        // Unreadable values and other parameters are ignored.
        assert_eq!(
            status(&format!("{base}#lcmd-ack=4&lcmd-status=x")),
            Some((Some(4), None))
        );
        assert_eq!(
            status(&format!("{base}#other=1&lcmd-status=-2&lcmd-ack=7")),
            Some((Some(7), Some(-2)))
        );
        assert_eq!(
            parse_report("file:///#lcmd-busy", &hosts),
            Some(Report::Busy)
        );
        assert_eq!(
            directory_report(&format!("{folder}#lcmd-ack=3&lcmd-status=1"), &hosts),
            Some((folder_a_b.into(), Some(3)))
        );
    }

    /// The generated bash and zsh prompt hooks report `$?` of the command
    /// that ended, and nothing else does.
    #[cfg(unix)]
    #[test]
    fn generated_prompt_hooks_report_the_exit_status() {
        let root = std::env::temp_dir().join(format!("lcmd-status-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for (shell, script, hook) in [
            (
                "bash",
                BASH_RC,
                "__lcmd_prompt_status\n__lcmd_prompt_command",
            ),
            ("zsh", ZSH_RC, "__lcmd_status\n__lcmd_precmd"),
        ] {
            if Command::new(shell).arg("-c").arg("true").output().is_err() {
                continue;
            }
            for (command, expected) in [("true", 0), ("false", 1), ("(exit 42)", 42)] {
                let output = Command::new(shell)
                    .env("HOME", &root)
                    .env_remove("ZDOTDIR")
                    .args([
                        "-c",
                        &format!(
                            "{script}\n{command}\n{hook}\nprintf 'user:%s\\n' $?\n__lcmd_osc7"
                        ),
                    ])
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                let uris: Vec<&str> = stdout
                    .split("\x1b]7;")
                    .skip(1)
                    .filter_map(|rest| rest.split('\x07').next())
                    .collect();
                assert_eq!(uris.len(), 2, "{shell} {command}: {stdout:?}");
                // What runs after the hook (user hooks, the prompt) still sees it.
                assert!(
                    stdout.contains(&format!("user:{expected}\n")),
                    "{shell} {command}: {stdout:?}"
                );
                let hosts = local_hosts();
                assert!(
                    matches!(
                        parse_report(uris[0], &hosts),
                        Some(Report::Prompt(_, Some(0), Some(status))) if status == expected
                    ),
                    "{shell} {command}: {}",
                    uris[0]
                );
                assert!(
                    matches!(
                        parse_report(uris[1], &hosts),
                        Some(Report::Prompt(_, Some(0), None))
                    ),
                    "{shell} {command}: {}",
                    uris[1]
                );
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Runs the generated bash and zsh functions non-interactively.
    #[cfg(unix)]
    #[test]
    fn generated_functions_report_and_change_directories() {
        let root = std::env::temp_dir().join(format!("lcmd-integration-{}", std::process::id()));
        let target = root.join("dir 'q' zażółć");
        std::fs::create_dir_all(&target).unwrap();
        for (shell, script, kind) in [
            ("bash", BASH_RC, ShellKind::Bash),
            ("zsh", ZSH_RC, ShellKind::Zsh),
            ("fish", FISH_INIT, ShellKind::Fish),
        ] {
            if Command::new(shell).arg("-c").arg("true").output().is_err() {
                continue;
            }
            let call = cd_input(target.to_str().unwrap(), kind, true, 5, 2);
            let call = call.trim_start_matches(['\x05', '\x15']).trim();
            let report = if kind == ShellKind::Fish {
                "__fish_update_cwd_osc"
            } else {
                "__lcmd_osc7"
            };
            let output = Command::new(shell)
                .env("HOME", &root)
                .env_remove("ZDOTDIR")
                .args(no_config(shell))
                .args([
                    "-c",
                    &format!("{script}\n{call}\n{report}\n__lcmd_cd 6 0 /nonexistent-lcmd"),
                ])
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("\x1b[2A\r\x1b[J"), "{shell}: {stdout:?}");
            let uri = stdout
                .split("\x1b]7;")
                .nth(1)
                .and_then(|rest| rest.split('\x07').next())
                .unwrap();
            assert_eq!(
                directory_report(uri, &local_hosts()),
                Some((target.clone(), Some(5))),
                "{shell}: {uri}"
            );
            assert!(!output.status.success(), "{shell}: failed cd must fail");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// fish and zsh change directory and acknowledge on `SIGUSR1`.
    // OSC 7 reports and SIGUSR1 come from the embedded terminal, which is Unix-only.
    #[cfg(unix)]
    #[test]
    fn signal_handlers_change_directory() {
        let root = std::env::temp_dir().join(format!("lcmd-signal-{}", std::process::id()));
        let target = root.join("dir 'q'\nline");
        std::fs::create_dir_all(&target).unwrap();
        let request = root.join("request");
        let mut content = b"8\0".to_vec();
        content.extend_from_slice(target.to_str().unwrap().as_bytes());
        content.push(0);
        std::fs::write(&request, content).unwrap();
        for (shell, script, signal) in [
            ("zsh", ZSH_RC, "kill -USR1 $$"),
            ("fish", FISH_INIT, "kill -USR1 $fish_pid"),
        ] {
            if Command::new(shell).arg("-c").arg("true").output().is_err() {
                continue;
            }
            let output = Command::new(shell)
                .env("HOME", &root)
                .env("LCMD_CWD_FILE", &request)
                .env_remove("ZDOTDIR")
                .args(no_config(shell))
                .args(["-c", &format!("{script}\n{signal}\nsleep 0.2\npwd")])
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let uri = stdout
                .split("\x1b]7;")
                .nth(1)
                .and_then(|rest| rest.split('\x07').next())
                .unwrap_or_default();
            assert_eq!(
                directory_report(uri, &local_hosts()),
                Some((target.clone(), Some(8))),
                "{shell}: {stdout:?}"
            );
            assert!(
                stdout.ends_with(&format!("{}\n", target.display())),
                "{shell}: {stdout:?}"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A prompt hook of the user's files that reports the folder too, as VTE's
    /// own (`/etc/profile.d/vte.sh`) does, must not take the report's place:
    /// the terminal keeps the last one, and only lcmd's says how the command
    /// ended.
    #[cfg(unix)]
    #[test]
    fn the_exit_status_is_in_the_last_report_of_a_prompt() {
        let root = std::env::temp_dir().join(format!("lcmd-hooks-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let hook = "other_hook() { printf '\\e]7;file://host/x\\a'; }\n";
        std::fs::write(
            root.join(".bashrc"),
            format!("{hook}PROMPT_COMMAND='other_hook;'\n"),
        )
        .unwrap();
        std::fs::write(
            root.join(".zshrc"),
            format!("{hook}precmd_functions=(other_hook)\n"),
        )
        .unwrap();

        let bash = format!("{BASH_RC}\nfalse\neval \"$PROMPT_COMMAND\"");
        let zsh = format!(
            "__lcmd_user_zdotdir={}\n{ZSH_RC}\nfalse\nfor f in $precmd_functions; do $f; done",
            root.display()
        );
        for (shell, args) in [("bash", ["-c", &bash]), ("zsh", ["-fc", &zsh])] {
            let Ok(output) = Command::new(shell).env("HOME", &root).args(args).output() else {
                continue;
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("file://host/x"), "{shell}: {stdout:?}");
            let last = stdout.rsplit("\x1b]7;").next().unwrap_or_default();
            assert!(last.contains("lcmd-status=1"), "{shell}: {stdout:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn bash_erases_multi_line_prompts() {
        if Command::new("bash").arg("-c").arg("true").output().is_err() {
            return;
        }
        let output = Command::new("bash")
            .env("HOME", "/nonexistent-lcmd")
            .args([
                "-c",
                &format!("{BASH_RC}\nPS1=$'top\\n\\w> '\n__lcmd_cd 3 2 /"),
            ])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "\x1b[3A\r\x1b[J");
    }

    #[test]
    fn windows_shells_are_detected() {
        for (program, kind) in [
            ("pwsh", ShellKind::PowerShell),
            (
                "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
                ShellKind::PowerShell,
            ),
            ("PowerShell.EXE", ShellKind::PowerShell),
            ("cmd.exe", ShellKind::Cmd),
            ("CMD", ShellKind::Cmd),
            ("nu", ShellKind::Other),
        ] {
            assert_eq!(ShellKind::detect(program), kind, "{program}");
        }
        assert!(ShellKind::PowerShell.tracks_submit() && ShellKind::Cmd.tracks_submit());
        assert!(!ShellKind::Bash.tracks_submit());
    }

    #[test]
    fn powershell_quotes_double_every_single_quote() {
        assert_eq!(quote("C:\\a b", ShellKind::PowerShell), "'C:\\a b'");
        assert_eq!(quote("it's", ShellKind::PowerShell), "'it''s'");
        assert_eq!(
            quote("\u{2018}x\u{2019}", ShellKind::PowerShell),
            "'\u{2018}\u{2018}x\u{2019}\u{2019}'"
        );
        assert_eq!(quote("C:\\a b", ShellKind::Cmd), "\"C:\\a b\"");
    }

    #[test]
    fn unquotable_windows_directories_are_rejected() {
        assert!(directory_is_quotable(
            "C:\\it's 100% (x)",
            ShellKind::PowerShell
        ));
        assert!(!directory_is_quotable("C:\\a\nb", ShellKind::PowerShell));
        assert!(directory_is_quotable("C:\\it's", ShellKind::Cmd));
        assert!(!directory_is_quotable("C:\\100%", ShellKind::Cmd));
        assert!(!directory_is_quotable("C:\\a\"b", ShellKind::Cmd));
        assert!(!directory_is_quotable("C:\\a\tb", ShellKind::Cmd));
    }

    #[test]
    fn windows_cd_input_clears_the_line_and_ends_with_cr() {
        let clear = "\x1b[1;5F\x1b[1;5H";
        assert_eq!(
            cd_input("C:\\x y", ShellKind::PowerShell, true, 4, 2),
            format!("{clear} __lcmd_cd 4 2 'C:\\x y'\r")
        );
        assert_eq!(
            cd_input("C:\\x", ShellKind::PowerShell, false, 4, 2),
            format!("{clear}Set-Location -LiteralPath 'C:\\x'\r")
        );
        assert_eq!(
            cd_input("D:\\x y", ShellKind::Cmd, true, 4, 2),
            format!("{clear}cd /d \"D:\\x y\"\r")
        );
    }

    #[test]
    fn drive_paths_convert_both_ways() {
        assert_eq!(
            windows_drive_path("/c:/x y/z").as_deref(),
            Some("C:\\x y\\z")
        );
        assert_eq!(windows_drive_path("/C:").as_deref(), Some("C:\\"));
        assert_eq!(windows_drive_path("/C:/").as_deref(), Some("C:\\"));
        assert_eq!(windows_drive_path("/CC:/x"), None);
        assert_eq!(windows_drive_path("/home/x"), None);
        assert_eq!(windows_drive_path("C:/x"), None);
        assert_eq!(
            uri_from_windows_path("C:\\x y\\\u{e9}").as_deref(),
            Some("file:///C:/x%20y/%C3%A9")
        );
        assert_eq!(
            uri_from_windows_path("C:\\").as_deref(),
            Some("file:///C:/")
        );
        assert_eq!(uri_from_windows_path("\\\\server\\share"), None);
        assert_eq!(uri_from_windows_path("relative"), None);
        let uri = uri_from_windows_path("E:\\a&b\\#c").unwrap();
        assert_eq!(
            percent_decode(uri.strip_prefix("file://").unwrap())
                .and_then(|path| windows_drive_path(&path))
                .as_deref(),
            Some("E:\\a&b\\#c")
        );
    }

    #[test]
    fn only_drive_paths_are_followed_on_windows() {
        let hosts = vec!["machine".to_owned()];
        let followed = |uri: &str| directory_from_uri_on(uri, &hosts, true);
        for uri in [
            "file:////server.invalid/share",
            "file://///server.invalid/share",
            "file:////server.invalid/share/sub",
            "file:///%5Cserver.invalid%5Cshare",
            "file:///%5C%5Cserver.invalid%5Cshare",
            "file:///%2F%2Fserver.invalid/share",
            "file:///%5C/server.invalid/share",
            "file:////%5Cserver.invalid/share",
            "file://localhost//server.invalid/share",
            "file://machine//server.invalid/share",
            "file:////?/UNC/server.invalid/share",
            "file://///%3F/UNC/server.invalid/share",
            "file:////./pipe/name",
            "file://///./pipe/name",
            "file:/%2Fserver.invalid/share",
            "file:////localhost/C$",
            "file://server.invalid/share",
            "file://server.invalid/C:/x",
            "file:///x",
        ] {
            assert_eq!(followed(uri), None, "{uri}");
        }
        for (uri, path) in [
            ("file:///C:/x%20y", "C:\\x y"),
            ("file://localhost/d:", "D:\\"),
            ("file://machine/C%3A/x", "C:\\x"),
            // Still on the drive, whatever follows its letter.
            (
                "file:///C://server.invalid/share",
                "C:\\\\server.invalid\\share",
            ),
            ("file:///C:/../..", "C:\\..\\.."),
        ] {
            assert_eq!(followed(uri), Some(PathBuf::from(path)), "{uri}");
        }
    }

    #[test]
    fn drive_uris_are_directories_only_on_windows() {
        let found = directory_from_uri("file:///C:/x%20y", &[]);
        if cfg!(windows) {
            assert_eq!(found, Some(PathBuf::from("C:\\x y")));
        } else {
            assert_eq!(found, None);
        }
    }

    #[test]
    fn powershell_and_cmd_integrations_do_not_touch_the_profile() {
        let launch = prepare(vec!["pwsh.exe".into()], Reports::Title);
        assert!(launch.integrated && launch.kind == ShellKind::PowerShell);
        assert_eq!(
            &launch.argv[1..4],
            ["-NoLogo", "-NoExit", "-EncodedCommand"]
        );
        let decoded = glib::base64_decode(&launch.argv[4]);
        let units: Vec<u16> = decoded
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&units).unwrap(),
            POWERSHELL_INIT.replace("\r\n", "\n")
        );

        let launch = prepare(vec!["cmd.exe".into()], Reports::Title);
        assert!(launch.integrated);
        assert!(launch.env[0].starts_with("PROMPT=$E]2;lcmd-path:$P|$T$E\\"));
        assert_eq!(cmd_prompt(Some("$P$G")), "$E]2;lcmd-path:$P|$T$E\\$P$G");
        assert_eq!(cmd_prompt(Some("")), "$E]2;lcmd-path:$P|$T$E\\$P$G");

        // Arguments given by the user disable the integration.
        let launch = prepare(vec!["pwsh.exe".into(), "-Login".into()], Reports::Title);
        assert!(!launch.integrated);
    }

    #[test]
    fn title_reports_replace_osc7() {
        let script = "printf '\\e]7;file://h/p\\e\\\\'";
        assert_eq!(Reports::Osc7.apply(script), script);
        assert_eq!(
            Reports::Title.apply(script),
            "printf '\\e]2;lcmd:file://h/p\\e\\\\'"
        );
    }
}
