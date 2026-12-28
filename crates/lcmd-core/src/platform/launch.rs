//! Running programs from the panel: which files count as programs, how the
//! user's launch rules decide what Enter does with them, and the command lines
//! that start them.
//!
//! Only local regular files can be programs; archive members, remote and
//! cloud files and virtual views never run. A file is a program when
//!
//! * on Unix, the current user may execute it (the permission bits checked
//!   against the effective user and groups, like `access(X_OK)`) **and** its
//!   content says so: a native binary (ELF, Mach-O, PE) or a `#!` script.
//!   Documents that carry the execute bit by accident (common on FAT/NTFS
//!   mounts and some shares) are therefore opened as documents. Files on
//!   file systems without Unix permissions (FAT, exFAT, SMB shares without the
//!   Unix extensions; see [`LocalVfs::keeps_unix_modes`](crate::LocalVfs::keeps_unix_modes))
//!   are never programs: their execute bits are made up;
//! * on Windows, its extension is one of `.exe .com .bat .cmd .ps1 .msi`.
//!
//! Nothing here starts a process; the application does that with the
//! [`RunCommand`]s built here. File names never go through a shell string.
//!
//! A rule can also open a file with an application of the user's choice
//! ([`LaunchAction::OpenWith`]); that does not run the file, and rules of the
//! kind [`RuleKind::AnyFile`] do it for files that are not programs, too.
//! [`decide`] puts the rules together.

use std::ffi::OsString;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::mask::Mask;

/// What kind of program a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramKind {
    /// A text file starting with `#!` (shell, Python, … script).
    Script,
    /// A native executable (ELF, Mach-O, PE) that is not one of the others.
    Binary,
    /// An `AppImage` (an ELF with the `AppImage` magic, or named `*.AppImage`).
    AppImage,
    /// A Windows `.bat` or `.cmd` file.
    Batch,
    /// A Windows PowerShell script (`.ps1`).
    PowerShell,
    /// A Windows `.exe` or `.com` program.
    Program,
    /// A Windows installer package (`.msi`).
    Installer,
}

/// A detected program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Program {
    pub kind: ProgramKind,
    /// The file system is mounted without permission to run programs: the
    /// file must not be started.
    pub no_exec: bool,
}

/// The kind a launch rule applies to. Unknown values in the file mean
/// [`RuleKind::Any`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    Script,
    Binary,
    AppImage,
    Batch,
    PowerShell,
    Program,
    Installer,
    /// Every file, programs too.
    #[serde(rename = "any-file")]
    AnyFile,
    /// Every program (also the fallback for unknown values).
    #[default]
    #[serde(other)]
    Any,
}

impl RuleKind {
    /// All values in the order Preferences lists them.
    pub const ALL: [Self; 9] = [
        Self::Any,
        Self::AnyFile,
        Self::Script,
        Self::Binary,
        Self::AppImage,
        Self::Batch,
        Self::PowerShell,
        Self::Program,
        Self::Installer,
    ];

    /// The name in the configuration file.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::AnyFile => "any-file",
            Self::Script => "script",
            Self::Binary => "binary",
            Self::AppImage => "appimage",
            Self::Batch => "batch",
            Self::PowerShell => "powershell",
            Self::Program => "program",
            Self::Installer => "installer",
        }
    }

    /// Whether a rule of this kind applies to a file that is a program of
    /// kind `program`, or not a program (`None`).
    #[must_use]
    pub fn matches(self, program: Option<ProgramKind>) -> bool {
        if self == Self::AnyFile {
            return true;
        }
        let Some(kind) = program else {
            return false;
        };
        matches!(
            (self, kind),
            (Self::Any, _)
                | (Self::Script, ProgramKind::Script)
                | (Self::Binary, ProgramKind::Binary)
                | (Self::AppImage, ProgramKind::AppImage)
                | (Self::Batch, ProgramKind::Batch)
                | (Self::PowerShell, ProgramKind::PowerShell)
                | (Self::Program, ProgramKind::Program)
                | (Self::Installer, ProgramKind::Installer)
        )
    }
}

/// What Enter does with a program. Unknown values in the file mean
/// [`LaunchAction::Ask`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchAction {
    /// Run it in a new external terminal window that stays open afterwards.
    Terminal,
    /// Run it as an independent process (own process group, no terminal).
    Detached,
    /// Open it as a document, like any other file.
    Open,
    /// Open it with the application of the rule; the file is not run.
    #[serde(rename = "open-with")]
    OpenWith,
    /// Ask each time (also the fallback for unknown values).
    #[default]
    #[serde(other)]
    Ask,
}

impl LaunchAction {
    pub const ALL: [Self; 5] = [
        Self::Terminal,
        Self::Detached,
        Self::Ask,
        Self::Open,
        Self::OpenWith,
    ];

    /// Whether the action starts the file itself (or offers to).
    #[must_use]
    pub const fn runs(self) -> bool {
        matches!(self, Self::Terminal | Self::Detached | Self::Ask)
    }

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Detached => "detached",
            Self::Ask => "ask",
            Self::Open => "open",
            Self::OpenWith => "open-with",
        }
    }
}

/// One launch rule: the first rule whose kind and mask match decides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchRule {
    pub kind: RuleKind,
    /// A file-name mask (`*.sh`, `(?i)*.AppImage`); empty matches every name.
    pub mask: String,
    pub action: LaunchAction,
    /// [`LaunchAction::OpenWith`]: the desktop id of an application picked
    /// from the list.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    /// [`LaunchAction::OpenWith`]: a command line with the placeholders of
    /// the file associations (`%f`, `{}`), when no `app` is set.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
}

/// The application of an "Open with" rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleApplication<'a> {
    /// An installed application, by desktop id.
    Desktop(&'a str),
    /// A command line.
    Command(&'a str),
}

impl LaunchRule {
    /// The application of the rule; `None` when none is stored.
    #[must_use]
    pub fn application(&self) -> Option<RuleApplication<'_>> {
        if !self.app.trim().is_empty() {
            Some(RuleApplication::Desktop(&self.app))
        } else if !self.command.trim().is_empty() {
            Some(RuleApplication::Command(&self.command))
        } else {
            None
        }
    }

    /// Whether the rule applies to the file `name` that is a program of kind
    /// `program`, or not a program (`None`). A rule with an invalid mask
    /// never matches.
    #[must_use]
    pub fn matches(&self, name: &str, program: Option<ProgramKind>) -> bool {
        self.kind.matches(program)
            && (self.mask.trim().is_empty()
                || Mask::parse(&self.mask).is_ok_and(|mask| mask.matches(name)))
    }
}

/// `[programs]` in `desktop.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProgramsConfig {
    /// Enter runs programs. Off: Enter opens them as documents.
    pub run_on_enter: bool,
    pub rules: Vec<LaunchRule>,
}

impl Default for ProgramsConfig {
    fn default() -> Self {
        Self {
            run_on_enter: true,
            rules: default_rules(),
        }
    }
}

/// The rules of a fresh configuration: scripts in a terminal, binaries
/// detached, Windows batch and PowerShell files in a terminal, anything else
/// asks.
#[must_use]
pub fn default_rules() -> Vec<LaunchRule> {
    let rule = |kind, action| LaunchRule {
        kind,
        mask: String::new(),
        action,
        app: String::new(),
        command: String::new(),
    };
    vec![
        rule(RuleKind::Script, LaunchAction::Terminal),
        rule(RuleKind::AppImage, LaunchAction::Detached),
        rule(RuleKind::Binary, LaunchAction::Detached),
        rule(RuleKind::Batch, LaunchAction::Terminal),
        rule(RuleKind::PowerShell, LaunchAction::Terminal),
        rule(RuleKind::Program, LaunchAction::Detached),
        rule(RuleKind::Installer, LaunchAction::Detached),
        rule(RuleKind::Any, LaunchAction::Ask),
    ]
}

/// What Enter does with a file, as far as the launch rules say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict<'a> {
    /// Open it as a document: file association, then default application.
    Document,
    /// Open it as a document, saying that it cannot be run from its file
    /// system (mounted `noexec`).
    NoExec,
    /// Open it with the application of this rule.
    OpenWith(&'a LaunchRule),
    /// Run the program of this kind, or ask ([`LaunchAction::runs`]).
    Run(LaunchAction, ProgramKind),
}

/// Applies the launch rules to the file `name`: the first rule that matches
/// decides. `program` is what [`detect`] says about the file (`None`: not a
/// program, or not a local file). `may_run` is false when programs are not run
/// here (Run programs with Enter is off, or the file is in a result view):
/// rules that run are then passed over, those that only open still count.
///
/// A program without a matching rule asks. A file that is not a program can
/// only match a rule of the kind [`RuleKind::AnyFile`], which opens it with
/// the rule's application or, whatever else it says, as a document.
#[must_use]
pub fn decide<'a>(
    rules: &'a [LaunchRule],
    name: &str,
    program: Option<Program>,
    may_run: bool,
) -> Verdict<'a> {
    let kind = program.map(|program| program.kind);
    let rule = rules
        .iter()
        .find(|rule| rule.matches(name, kind) && (may_run || !rule.action.runs()));
    if let Some(rule) = rule
        && rule.action == LaunchAction::OpenWith
    {
        return Verdict::OpenWith(rule);
    }
    let Some(program) = program.filter(|_| may_run) else {
        return Verdict::Document;
    };
    if program.no_exec {
        return Verdict::NoExec;
    }
    match rule.map_or(LaunchAction::Ask, |rule| rule.action) {
        action if action.runs() => Verdict::Run(action, program.kind),
        _ => Verdict::Document,
    }
}

/// How many leading bytes [`classify_content`] looks at.
pub const HEAD_LEN: usize = 64;

/// Classifies a file on Unix by its name and first bytes (the permission
/// check is separate). `None` for documents and everything else.
#[must_use]
pub fn classify_content(name: &str, head: &[u8]) -> Option<ProgramKind> {
    if head.starts_with(b"#!") {
        return Some(ProgramKind::Script);
    }
    if !is_native_binary(head) {
        return None;
    }
    let appimage_magic =
        head.starts_with(b"\x7fELF") && matches!(head.get(8..11), Some(b"AI\x01" | b"AI\x02"));
    if appimage_magic || name.to_ascii_lowercase().ends_with(".appimage") {
        Some(ProgramKind::AppImage)
    } else {
        Some(ProgramKind::Binary)
    }
}

/// Thin Mach-O magic numbers (both byte orders, 32 and 64 bit).
const THIN: [[u8; 4]; 4] = [
    [0xfe, 0xed, 0xfa, 0xce],
    [0xfe, 0xed, 0xfa, 0xcf],
    [0xce, 0xfa, 0xed, 0xfe],
    [0xcf, 0xfa, 0xed, 0xfe],
];

pub(super) fn is_native_binary(head: &[u8]) -> bool {
    if head.starts_with(b"\x7fELF") {
        return true;
    }
    // Mach-O, thin (both byte orders, 32 and 64 bit) and fat. `cafebabe` is
    // also a Java class file: a fat binary has a small architecture count.
    if head.len() >= 4 && THIN.contains(&[head[0], head[1], head[2], head[3]]) {
        return true;
    }
    if head.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) && head.len() >= 8 {
        let count = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
        return (1..=30).contains(&count);
    }
    // PE: `MZ` and a header offset at 0x3c.
    head.len() >= 0x40 && head.starts_with(b"MZ")
}

/// Classifies a file on Windows by its extension.
#[must_use]
pub fn classify_windows(name: &str) -> Option<ProgramKind> {
    let extension = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "exe" | "com" => Some(ProgramKind::Program),
        "bat" | "cmd" => Some(ProgramKind::Batch),
        "ps1" => Some(ProgramKind::PowerShell),
        "msi" => Some(ProgramKind::Installer),
        _ => None,
    }
}

/// Whether a user with the given identity may execute a file with these
/// permission bits and owner (`access(X_OK)` for a regular file; root needs
/// any execute bit).
#[must_use]
pub fn mode_allows_exec(mode: u32, owner: u32, group: u32, user: u32, user_groups: &[u32]) -> bool {
    if user == 0 {
        mode & 0o111 != 0
    } else if owner == user {
        mode & 0o100 != 0
    } else if user_groups.contains(&group) {
        mode & 0o010 != 0
    } else {
        mode & 0o001 != 0
    }
}

/// Whether `path` is on a file system mounted `noexec` (Linux; `false`
/// elsewhere or when unknown).
#[must_use]
pub fn on_no_exec_mount(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        rustix::fs::statvfs(path)
            .is_ok_and(|info| info.f_flag.contains(rustix::fs::StatVfsMountFlags::NOEXEC))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// Detects whether the local file at `path` is a program the user can run.
/// Follows symbolic links; folders, special files and unreadable files are
/// not programs.
#[must_use]
pub fn detect(path: &Path) -> Option<Program> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let name = path.file_name()?.to_string_lossy();
    let kind = detect_kind(path, &name, &metadata)?;
    Some(Program {
        kind,
        no_exec: on_no_exec_mount(path),
    })
}

#[cfg(unix)]
fn detect_kind(path: &Path, name: &str, metadata: &std::fs::Metadata) -> Option<ProgramKind> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let mut groups: Vec<u32> = nix::unistd::getgroups()
        .unwrap_or_default()
        .into_iter()
        .map(nix::unistd::Gid::as_raw)
        .collect();
    groups.push(nix::unistd::getegid().as_raw());
    if !mode_allows_exec(
        metadata.mode(),
        metadata.uid(),
        metadata.gid(),
        nix::unistd::geteuid().as_raw(),
        &groups,
    ) || !crate::LocalVfs::keeps_unix_modes(path)
    {
        return None;
    }
    let mut head = [0_u8; HEAD_LEN];
    let mut file = std::fs::File::open(path).ok()?;
    let mut filled = 0;
    while filled < HEAD_LEN {
        match file.read(&mut head[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(count) => filled += count,
        }
    }
    classify_content(name, &head[..filled])
}

#[cfg(not(unix))]
fn detect_kind(_path: &Path, name: &str, _metadata: &std::fs::Metadata) -> Option<ProgramKind> {
    classify_windows(name)
}

/// A program and its arguments, to hand to `Command` (never to a shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
}

impl RunCommand {
    fn new(program: impl Into<OsString>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(OsString::from).collect(),
        }
    }

    /// Program and arguments as one list.
    #[must_use]
    pub fn argv(&self) -> Vec<OsString> {
        std::iter::once(self.program.clone())
            .chain(self.args.iter().cloned())
            .collect()
    }
}

/// The command that runs `path` as an independent process. `path` must be
/// absolute (so that a name starting with `-` is never an option).
#[must_use]
pub fn detached_command(kind: ProgramKind, path: &Path, windows: bool) -> RunCommand {
    let path_arg = path.as_os_str().to_owned();
    if !windows {
        return RunCommand {
            program: path_arg,
            args: Vec::new(),
        };
    }
    match kind {
        ProgramKind::Batch => RunCommand {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), path_arg],
        },
        ProgramKind::PowerShell => RunCommand {
            program: "powershell.exe".into(),
            args: vec!["-NoProfile".into(), "-File".into(), path_arg],
        },
        ProgramKind::Installer => RunCommand {
            program: "msiexec.exe".into(),
            args: vec!["/i".into(), path_arg],
        },
        _ => RunCommand {
            program: path_arg,
            args: Vec::new(),
        },
    }
}

/// The command a terminal window runs for `path`, keeping the window open
/// afterwards. On Unix this is `sh -c '"$0"; …' path message`: the file is
/// `$0` and the text shown before the window waits for Enter is `$1`, so
/// nothing is interpolated into the script. On Windows the window is a
/// `cmd.exe /K` or `powershell.exe -NoExit` session.
#[must_use]
pub fn terminal_command(
    kind: ProgramKind,
    path: &Path,
    windows: bool,
    close_message: &str,
) -> RunCommand {
    if !windows {
        return RunCommand {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                r#""$0"; printf '\n%s ' "$1"; IFS= read -r _"#.into(),
                path.as_os_str().to_owned(),
                close_message.into(),
            ],
        };
    }
    let path_arg = path.as_os_str().to_owned();
    if kind == ProgramKind::PowerShell {
        return RunCommand {
            program: "powershell.exe".into(),
            args: vec!["-NoExit".into(), "-File".into(), path_arg],
        };
    }
    // A batch file runs directly inside the `cmd.exe /K` session.
    let inner = if kind == ProgramKind::Batch {
        RunCommand {
            program: path_arg,
            args: Vec::new(),
        }
    } else {
        detached_command(kind, path, true)
    };
    let mut command = RunCommand::new("cmd.exe", &["/K"]);
    command.args.push(inner.program);
    command.args.extend(inner.args);
    command
}

/// The system's words for why `program` could not be started, without Rust's
/// "(os error N)" and with the name in place of the "%1" that Windows leaves in
/// some of them ("%1 is not a valid Win32 application").
#[must_use]
pub fn failure_reason(error: &std::io::Error, program: &Path) -> String {
    let text = error.to_string();
    let text = text
        .rfind(" (os error ")
        .map_or(text.as_str(), |index| &text[..index]);
    let name = program
        .file_name()
        .unwrap_or(program.as_os_str())
        .to_string_lossy();
    text.replace("%1", &name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(kind: RuleKind, mask: &str, action: LaunchAction) -> LaunchRule {
        LaunchRule {
            kind,
            mask: mask.into(),
            action,
            ..LaunchRule::default()
        }
    }

    fn open_with(kind: RuleKind, mask: &str, app: &str) -> LaunchRule {
        LaunchRule {
            app: app.into(),
            ..rule(kind, mask, LaunchAction::OpenWith)
        }
    }

    fn program(kind: ProgramKind) -> Program {
        Program {
            kind,
            no_exec: false,
        }
    }

    /// The action of the first matching rule for a program, `Ask` without one.
    fn action_for(rules: &[LaunchRule], name: &str, kind: ProgramKind) -> LaunchAction {
        match decide(rules, name, Some(program(kind)), true) {
            Verdict::Run(action, _) => action,
            Verdict::OpenWith(_) => LaunchAction::OpenWith,
            Verdict::Document => LaunchAction::Open,
            Verdict::NoExec => panic!("not a noexec program"),
        }
    }

    #[test]
    fn a_failure_names_the_program_instead_of_windows_placeholders() {
        let error = std::io::Error::other("This version of %1 is not compatible (os error 216)");
        assert_eq!(
            failure_reason(&error, Path::new("/games/old.exe")),
            "This version of old.exe is not compatible"
        );
        let error = std::io::Error::other("program not found");
        assert_eq!(
            failure_reason(&error, Path::new("tool")),
            "program not found"
        );
    }

    #[test]
    fn content_decides_what_is_a_program() {
        let elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0";
        assert_eq!(classify_content("tool", elf), Some(ProgramKind::Binary));
        assert_eq!(
            classify_content("Tool.AppImage", elf),
            Some(ProgramKind::AppImage)
        );
        let mut appimage = elf.to_vec();
        appimage[8..11].copy_from_slice(b"AI\x02");
        assert_eq!(
            classify_content("tool", &appimage),
            Some(ProgramKind::AppImage)
        );
        assert_eq!(
            classify_content("run", b"#!/bin/sh\necho\n"),
            Some(ProgramKind::Script)
        );
        // Documents with the execute bit are not programs.
        assert_eq!(classify_content("notes.txt", b"hello world"), None);
        assert_eq!(classify_content("photo.jpg", b"\xff\xd8\xff\xe0"), None);
        assert_eq!(classify_content("empty", b""), None);
        // A Java class file is not a Mach-O fat binary; a PE needs a header.
        assert_eq!(
            classify_content("A.class", b"\xca\xfe\xba\xbe\0\0\0\x34"),
            None
        );
        assert_eq!(
            classify_content("fat", b"\xca\xfe\xba\xbe\0\0\0\x02"),
            Some(ProgramKind::Binary)
        );
        assert_eq!(classify_content("mz.txt", b"MZ is a name"), None);
        let mut pe = vec![0_u8; 0x40];
        pe[..2].copy_from_slice(b"MZ");
        assert_eq!(classify_content("a.exe", &pe), Some(ProgramKind::Binary));
    }

    #[test]
    fn windows_programs_are_found_by_extension() {
        let kind = |name| classify_windows(name);
        assert_eq!(kind("setup.EXE"), Some(ProgramKind::Program));
        assert_eq!(kind("a.com"), Some(ProgramKind::Program));
        assert_eq!(kind("a.bat"), Some(ProgramKind::Batch));
        assert_eq!(kind("a.CMD"), Some(ProgramKind::Batch));
        assert_eq!(kind("a.ps1"), Some(ProgramKind::PowerShell));
        assert_eq!(kind("a.msi"), Some(ProgramKind::Installer));
        assert_eq!(kind("a.txt"), None);
        assert_eq!(kind("exe"), None);
    }

    #[test]
    fn mode_bits_are_checked_against_the_user() {
        // owner, group, other
        assert!(mode_allows_exec(0o100, 1000, 100, 1000, &[100]));
        assert!(!mode_allows_exec(0o010, 1000, 100, 1000, &[100]));
        assert!(mode_allows_exec(0o010, 1, 100, 1000, &[100]));
        assert!(!mode_allows_exec(0o100, 1, 100, 1000, &[100]));
        assert!(mode_allows_exec(0o001, 1, 2, 1000, &[100]));
        assert!(!mode_allows_exec(0o644, 1, 2, 1000, &[100]));
        assert!(mode_allows_exec(0o010, 1, 2, 0, &[]));
        assert!(!mode_allows_exec(0o644, 1, 2, 0, &[]));
    }

    #[test]
    fn first_matching_rule_decides() {
        let rules = vec![
            rule(RuleKind::Script, "*.py", LaunchAction::Detached),
            rule(RuleKind::Script, "", LaunchAction::Terminal),
            rule(RuleKind::Any, "(?i)*.run", LaunchAction::Open),
        ];
        let action = |name, kind| action_for(&rules, name, kind);
        assert_eq!(action("a.py", ProgramKind::Script), LaunchAction::Detached);
        assert_eq!(action("a.sh", ProgramKind::Script), LaunchAction::Terminal);
        assert_eq!(action("A.RUN", ProgramKind::Binary), LaunchAction::Open);
        assert_eq!(action("a", ProgramKind::Binary), LaunchAction::Ask);
        assert_eq!(action_for(&[], "a", ProgramKind::Script), LaunchAction::Ask);
    }

    #[test]
    fn decisions_by_file_rules_and_place() {
        use LaunchAction::{Ask, Detached, Open, Terminal};
        use ProgramKind::{Binary, Script};
        let rules = vec![
            open_with(RuleKind::AnyFile, "*.md", "editor.desktop"),
            rule(RuleKind::Script, "*.sh", Terminal),
            open_with(RuleKind::Script, "", "viewer.desktop"),
            // Hand-edited: an action that means nothing for a document.
            rule(RuleKind::AnyFile, "*.bin", Terminal),
            rule(RuleKind::Any, "*.log", Detached),
            open_with(RuleKind::AnyFile, "*.log", "log.desktop"),
            rule(RuleKind::AnyFile, "*.txt", Open),
            open_with(RuleKind::AnyFile, "*.t*", "other.desktop"),
        ];
        let noexec = Some(Program {
            kind: Script,
            no_exec: true,
        });
        let with = |index: usize| Verdict::OpenWith(&rules[index]);
        let cases = [
            // name, program, may run, expected
            ("a.md", None, true, with(0)),
            ("a.md", None, false, with(0)),
            ("a.md", Some(program(Script)), true, with(0)),
            ("a.md", noexec, true, with(0)),
            ("a.sh", None, true, Verdict::Document),
            (
                "a.sh",
                Some(program(Script)),
                true,
                Verdict::Run(Terminal, Script),
            ),
            // Not run: the running rule is passed over.
            ("a.sh", Some(program(Script)), false, with(2)),
            ("a.sh", noexec, true, Verdict::NoExec),
            ("a.py", noexec, true, with(2)),
            ("a.bin", None, true, Verdict::Document),
            (
                "a.bin",
                Some(program(Binary)),
                true,
                Verdict::Run(Terminal, Binary),
            ),
            ("a.log", None, true, with(5)),
            (
                "a.log",
                Some(program(Binary)),
                true,
                Verdict::Run(Detached, Binary),
            ),
            ("a.log", Some(program(Binary)), false, with(5)),
            ("a.txt", None, true, Verdict::Document),
            ("a.tsv", None, true, with(7)),
            // No rule at all.
            ("a.c", None, true, Verdict::Document),
            ("a", Some(program(Binary)), true, Verdict::Run(Ask, Binary)),
            ("a", Some(program(Binary)), false, Verdict::Document),
        ];
        for (name, program, may_run, expected) in cases {
            assert_eq!(
                decide(&rules, name, program, may_run),
                expected,
                "{name} {program:?} {may_run}"
            );
        }
        // Defaults: nothing changes for documents.
        assert_eq!(
            decide(&default_rules(), "a.md", None, true),
            Verdict::Document
        );
        // An empty mask of "Any file" catches everything.
        let all = [open_with(RuleKind::AnyFile, "", "x.desktop")];
        assert_eq!(
            decide(&all, "whatever", None, true),
            Verdict::OpenWith(&all[0])
        );
        // An invalid mask never matches.
        let bad = [open_with(RuleKind::AnyFile, "regex:(", "x.desktop")];
        assert_eq!(decide(&bad, "(", None, true), Verdict::Document);
    }

    #[test]
    fn the_application_of_a_rule() {
        let mut rule = rule(RuleKind::AnyFile, "", LaunchAction::OpenWith);
        assert_eq!(rule.application(), None);
        rule.command = "view %f".into();
        assert_eq!(
            rule.application(),
            Some(RuleApplication::Command("view %f"))
        );
        rule.app = "a.desktop".into();
        assert_eq!(
            rule.application(),
            Some(RuleApplication::Desktop("a.desktop"))
        );
    }

    #[test]
    fn open_with_rules_round_trip_and_old_files_load() {
        let config = ProgramsConfig {
            run_on_enter: true,
            rules: vec![
                open_with(RuleKind::AnyFile, "*.md", "editor.desktop"),
                LaunchRule {
                    command: "view \"%f\"".into(),
                    ..rule(RuleKind::AnyFile, "*.log", LaunchAction::OpenWith)
                },
            ],
        };
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("kind = \"any-file\""), "{text}");
        assert!(text.contains("action = \"open-with\""), "{text}");
        assert_eq!(toml::from_str::<ProgramsConfig>(&text).unwrap(), config);
        // A rule without an application is written as before.
        let old = toml::to_string(&ProgramsConfig::default()).unwrap();
        assert!(
            !old.contains("app =") && !old.contains("command ="),
            "{old}"
        );
        let loaded: ProgramsConfig =
            toml::from_str("[[rules]]\nkind = \"script\"\naction = \"terminal\"\n").unwrap();
        assert_eq!(
            loaded.rules,
            [rule(RuleKind::Script, "", LaunchAction::Terminal)]
        );
    }

    /// lcmd 0.6 has neither the kind nor the action nor the two fields: its
    /// types, copied here, read the new file as "Any program", "Ask".
    #[test]
    fn version_0_6_reads_open_with_rules() {
        #[derive(Debug, Default, PartialEq, Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum OldKind {
            Script,
            #[default]
            #[serde(other)]
            Any,
        }
        #[derive(Debug, Default, PartialEq, Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum OldAction {
            Terminal,
            #[default]
            #[serde(other)]
            Ask,
        }
        #[derive(Debug, Default, Deserialize)]
        #[serde(default)]
        struct OldRule {
            kind: OldKind,
            mask: String,
            action: OldAction,
        }
        #[derive(Deserialize)]
        struct OldConfig {
            rules: Vec<OldRule>,
        }
        let new = ProgramsConfig {
            run_on_enter: true,
            rules: vec![
                open_with(RuleKind::AnyFile, "*.md", "editor.desktop"),
                open_with(RuleKind::Script, "", "editor.desktop"),
            ],
        };
        let old: OldConfig = toml::from_str(&toml::to_string(&new).unwrap()).unwrap();
        assert_eq!(old.rules[0].kind, OldKind::Any);
        assert_eq!(old.rules[0].mask, "*.md");
        assert_eq!(old.rules[0].action, OldAction::Ask);
        assert_eq!(old.rules[1].kind, OldKind::Script);
        assert_eq!(old.rules[1].action, OldAction::Ask);
    }

    #[test]
    fn default_rules_follow_the_documented_table() {
        let rules = default_rules();
        let action = |kind| action_for(&rules, "x", kind);
        assert_eq!(action(ProgramKind::Script), LaunchAction::Terminal);
        assert_eq!(action(ProgramKind::Binary), LaunchAction::Detached);
        assert_eq!(action(ProgramKind::AppImage), LaunchAction::Detached);
        assert_eq!(action(ProgramKind::Batch), LaunchAction::Terminal);
        assert_eq!(action(ProgramKind::PowerShell), LaunchAction::Terminal);
        assert_eq!(action(ProgramKind::Program), LaunchAction::Detached);
        assert_eq!(action(ProgramKind::Installer), LaunchAction::Detached);
    }

    #[test]
    fn rules_round_trip_through_toml_and_unknown_values_are_safe() {
        let config = ProgramsConfig::default();
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("kind = \"appimage\""), "{text}");
        assert_eq!(toml::from_str::<ProgramsConfig>(&text).unwrap(), config);
        let odd: ProgramsConfig =
            toml::from_str("[[rules]]\nkind = \"alien\"\naction = \"explode\"\nmask = \"*.x\"\n")
                .unwrap();
        assert!(odd.run_on_enter);
        assert_eq!(odd.rules[0].kind, RuleKind::Any);
        assert_eq!(odd.rules[0].action, LaunchAction::Ask);
        let empty: ProgramsConfig = toml::from_str("rules = []").unwrap();
        assert_eq!(empty.rules.len(), 0);
        for kind in RuleKind::ALL {
            let text = toml::to_string(&LaunchRule {
                kind,
                ..LaunchRule::default()
            })
            .unwrap();
            assert!(text.contains(kind.id()), "{text}");
        }
    }

    #[test]
    fn commands_never_put_the_file_name_into_a_shell_string() {
        let path = Path::new("/tmp/-rf; echo $(x) 'q'.sh");
        let terminal = terminal_command(ProgramKind::Script, path, false, "Press Enter");
        assert_eq!(terminal.program, "sh");
        assert!(terminal.args[1].to_string_lossy().contains("\"$0\""));
        assert!(!terminal.args[1].to_string_lossy().contains("echo $(x)"));
        assert_eq!(terminal.args[2], path.as_os_str());
        assert_eq!(terminal.args[3], "Press Enter");
        let detached = detached_command(ProgramKind::Binary, path, false);
        assert_eq!(detached.program, path.as_os_str());
        assert_eq!(detached.args.len(), 0);
    }

    #[test]
    fn windows_commands() {
        let path = Path::new(r"C:\x\a.ps1");
        let ps = detached_command(ProgramKind::PowerShell, path, true);
        assert_eq!(ps.program, "powershell.exe");
        assert_eq!(ps.args.last().unwrap(), path.as_os_str());
        let msi = detached_command(ProgramKind::Installer, Path::new(r"C:\a.msi"), true);
        assert_eq!(msi.argv()[..2], ["msiexec.exe", "/i"].map(OsString::from));
        let exe = detached_command(ProgramKind::Program, Path::new(r"C:\a.exe"), true);
        assert_eq!(exe.program, r"C:\a.exe");
        let bat = terminal_command(ProgramKind::Batch, Path::new(r"C:\a.bat"), true, "");
        assert_eq!(
            bat.argv(),
            ["cmd.exe", "/K", r"C:\a.bat"].map(OsString::from)
        );
        let ps_terminal = terminal_command(ProgramKind::PowerShell, path, true, "");
        assert_eq!(ps_terminal.args[0], "-NoExit");
    }

    #[cfg(unix)]
    #[test]
    fn detects_files_on_disk() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let write = |name: &str, content: &[u8], mode: u32| {
            let path = directory.path().join(name);
            std::fs::write(&path, content).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        let script = write("script", b"#!/bin/sh\ntrue\n", 0o755);
        assert_eq!(detect(&script).map(|p| p.kind), Some(ProgramKind::Script));
        let plain = write("plain", b"#!/bin/sh\ntrue\n", 0o644);
        assert_eq!(detect(&plain), None);
        let text = write("notes.txt", b"hello", 0o755);
        assert_eq!(detect(&text), None);
        let elf = write("elf", b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0", 0o700);
        assert_eq!(detect(&elf).map(|p| p.kind), Some(ProgramKind::Binary));
        assert_eq!(detect(directory.path()), None);
        assert_eq!(detect(&directory.path().join("missing")), None);
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&script, &link).unwrap();
        assert_eq!(detect(&link).map(|p| p.kind), Some(ProgramKind::Script));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_is_mounted_noexec_or_the_check_does_not_fail() {
        // Not a fixed expectation (mount options differ); the call must work
        // on a missing path without panicking.
        assert!(!on_no_exec_mount(Path::new("/definitely/not/here")));
    }
}
