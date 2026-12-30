//! WSL distributions of Windows as shells of the terminal panel: the list of
//! distributions, the value of the setting, the paths of the two sides and
//! the reports of the shell integration.
//!
//! The list comes from the registry only, so that nothing is started by
//! looking. Paths are translated here, with the drive mounts the shell itself
//! reports, and nothing is asked of a `\\wsl.localhost` folder, which would
//! start a stopped distribution and block.
//!
//! Paths that come from a distribution are data of another system: they are
//! only ever compared, listed or quoted.

use std::cell::RefCell;
use std::path::PathBuf;

/// What starts a value of `terminal.shell` that names a distribution.
const SETTING_PREFIX: &str = "wsl:";

/// The distributions Docker makes for itself: not shells to work in.
const HIDDEN: [&str; 2] = ["docker-desktop", "docker-desktop-data"];

/// The registry's `State` of a distribution that is installed.
const INSTALLED: u32 = 1;

/// Characters that Windows does not allow in names. WSL stores each as the
/// private-use character U+F000 + its code, on Windows drives and on
/// `\\wsl.localhost` alike.
const RESERVED: [char; 8] = ['"', '*', ':', '<', '>', '?', '\\', '|'];
const PRIVATE_USE: u32 = 0xF000;

/// An installed distribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Distribution {
    pub name: String,
    /// Its first start still has to set it up (the registry's `RunOOBE`).
    pub first_run: bool,
}

/// A distribution as the registry describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registered {
    pub name: String,
    pub state: Option<u32>,
    pub run_oobe: Option<u32>,
}

/// The distributions to offer, by name.
#[must_use]
pub fn distributions(registered: Vec<Registered>) -> Vec<Distribution> {
    let mut found: Vec<Distribution> = registered
        .into_iter()
        .filter(|entry| entry.state.is_none_or(|state| state == INSTALLED))
        .filter(|entry| {
            // The name is an argument of `wsl.exe`.
            !entry.name.is_empty()
                && !entry.name.starts_with('-')
                && !entry.name.chars().any(char::is_control)
                && !HIDDEN
                    .iter()
                    .any(|hidden| hidden.eq_ignore_ascii_case(&entry.name))
        })
        .map(|entry| Distribution {
            first_run: entry.run_oobe == Some(1),
            name: entry.name,
        })
        .collect();
    found.sort_by_key(|distribution| distribution.name.to_lowercase());
    found
}

/// The value of `terminal.shell` for the distribution `name`.
#[must_use]
pub fn setting_value(name: &str) -> String {
    format!("{SETTING_PREFIX}{name}")
}

/// The distribution a value of `terminal.shell` names.
#[must_use]
pub fn distribution_in(value: &str) -> Option<&str> {
    value
        .strip_prefix(SETTING_PREFIX)
        .filter(|name| !name.is_empty())
}

thread_local! {
    static STAND_IN: RefCell<Option<(PathBuf, Vec<Distribution>)>> = const { RefCell::new(None) };
}

/// Makes `program` stand for `wsl.exe` and `installed` for the registry, on
/// this thread: for tests.
#[doc(hidden)]
pub fn set_stand_in(stand_in: Option<(PathBuf, Vec<Distribution>)>) {
    STAND_IN.with(|cell| *cell.borrow_mut() = stand_in);
}

/// The installed distributions; none without WSL.
#[must_use]
pub fn installed() -> Vec<Distribution> {
    STAND_IN
        .with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|(_, installed)| installed.clone())
        })
        .unwrap_or_else(|| distributions(registry()))
}

/// The program that starts a distribution.
#[must_use]
pub fn program() -> PathBuf {
    if let Some(stand_in) =
        STAND_IN.with(|cell| cell.borrow().as_ref().map(|(program, _)| program.clone()))
    {
        return stand_in;
    }
    // By its full path, so that a `wsl.exe` of a folder in `PATH` is not run.
    std::env::var_os("SystemRoot").map_or_else(
        || PathBuf::from("wsl.exe"),
        |root| PathBuf::from(root).join("System32").join("wsl.exe"),
    )
}

#[cfg(windows)]
fn registry() -> Vec<Registered> {
    let Ok(root) =
        windows_registry::CURRENT_USER.open(r"Software\Microsoft\Windows\CurrentVersion\Lxss")
    else {
        return Vec::new();
    };
    let Ok(keys) = root.keys() else {
        return Vec::new();
    };
    keys.filter_map(|key| {
        let key = root.open(&key).ok()?;
        Some(Registered {
            name: key.get_string("DistributionName").ok()?,
            state: key.get_u32("State").ok(),
            run_oobe: key.get_u32("RunOOBE").ok(),
        })
    })
    .collect()
}

#[cfg(not(windows))]
fn registry() -> Vec<Registered> {
    Vec::new()
}

/// `WSLENV` with `names` added to what `existing` already passes into a
/// distribution.
#[must_use]
pub fn wslenv(existing: Option<&str>, names: &[&str]) -> String {
    existing
        .into_iter()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .chain(names.iter().map(|name| format!("{name}/u")))
        .collect::<Vec<_>>()
        .join(":")
}

/// The Linux name of the Windows name `name`.
#[must_use]
pub fn linux_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            u32::from(c)
                .checked_sub(PRIVATE_USE)
                .and_then(|code| char::from_u32(code).filter(|_| code < 0x80))
                .filter(|plain| RESERVED.contains(plain) || ('\x01'..' ').contains(plain))
                .unwrap_or(c)
        })
        .collect()
}

/// The name Windows lists for the Linux name `name`.
fn windows_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if RESERVED.contains(&c) || ('\x01'..' ').contains(&c) {
                char::from_u32(PRIVATE_USE + u32::from(c)).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

/// `path` without the `\\?\` prefix.
fn plain_windows(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
    }
}

/// The distribution and the path below it of a `\\wsl.localhost` (or
/// `\\wsl$`) folder.
fn share_parts(path: &str) -> Option<(String, Vec<String>)> {
    let path = plain_windows(path).replace('/', "\\");
    let mut parts = path.strip_prefix(r"\\")?.split('\\');
    let server = parts.next()?;
    if !(server.eq_ignore_ascii_case("wsl.localhost") || server.eq_ignore_ascii_case("wsl$")) {
        return None;
    }
    let name = parts.next().filter(|name| !name.is_empty())?.to_owned();
    Some((
        name,
        parts
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
    ))
}

/// Whether `path` is inside a distribution (`\\wsl.localhost\…`): looking at
/// it may start the distribution and take seconds.
#[must_use]
pub fn is_share(path: &str) -> bool {
    share_parts(path).is_some()
}

/// The components of `path`, and whether it is written the Windows way.
fn components(path: &str, windows: bool) -> impl Iterator<Item = &str> {
    path.split(move |c| c == '/' || (windows && c == '\\'))
        .filter(|part| !part.is_empty())
}

/// A drive (or share) the distribution has mounted.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mount {
    /// Where it is in the distribution.
    point: String,
    /// What it is in Windows: `C:\`, `\\server\share`.
    source: String,
}

/// The Windows folders a distribution has mounted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mounts(Vec<Mount>);

/// A field of `/proc/mounts` without its octal escapes (`\040`, `\134`).
fn unescape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut rest = field;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let code = rest
            .get(at + 1..at + 4)
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        if let Some(code) = code {
            out.push(char::from(code));
            rest = &rest[at + 4..];
        } else {
            out.push('\\');
            rest = &rest[at + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// Whether `source` names a folder: a drive or a share of Windows, or (for a
/// stand-in) a Unix path.
fn is_folder(source: &str) -> bool {
    crate::winpath::starts_with_drive(source)
        || source.starts_with(r"\\")
        || source.starts_with('/')
}

impl Mounts {
    /// The Windows folders in lines of `/proc/mounts`: WSL 1 lists them as
    /// `drvfs`, WSL 2 as `9p` with `aname=drvfs`.
    #[must_use]
    pub fn parse(table: &str) -> Self {
        let mounts = table
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                let source = unescape(fields.next()?);
                let point = unescape(fields.next()?);
                let kind = fields.next()?;
                let options = fields.next().unwrap_or_default();
                let drvfs = kind == "drvfs"
                    || source.starts_with("drvfs")
                    || options.split([',', ';']).any(|o| o == "aname=drvfs");
                if !drvfs || !point.starts_with('/') {
                    return None;
                }
                let source = if is_folder(&source) {
                    source
                } else {
                    unescape(
                        options
                            .split([',', ';'])
                            .find_map(|option| option.strip_prefix("path="))?,
                    )
                };
                is_folder(&source).then_some(Mount { point, source })
            })
            .take(64)
            .collect();
        Self(mounts)
    }

    /// The path in the distribution `name` of the Windows folder `path`;
    /// `None` when it is not reachable from there.
    #[must_use]
    pub fn to_linux(&self, name: &str, path: &str) -> Option<String> {
        if let Some((distribution, parts)) = share_parts(path) {
            if !distribution.eq_ignore_ascii_case(name) {
                return None;
            }
            let parts: Vec<String> = parts.iter().map(|part| linux_name(part)).collect();
            return Some(format!("/{}", parts.join("/")));
        }
        let path = plain_windows(path);
        let (mount, rest) = self
            .0
            .iter()
            .filter_map(|mount| {
                let windows = !mount.source.starts_with('/');
                if windows && path.starts_with(r"\\") != mount.source.starts_with(r"\\") {
                    return None;
                }
                let mut rest = components(&path, windows);
                for expected in components(&mount.source, windows) {
                    let part = rest.next()?;
                    let same = if windows {
                        part.to_lowercase() == expected.to_lowercase()
                    } else {
                        part == expected
                    };
                    if !same {
                        return None;
                    }
                }
                Some((mount, rest.map(linux_name).collect::<Vec<_>>()))
            })
            .max_by_key(|(mount, _)| mount.source.len())?;
        let mut linux = mount.point.trim_end_matches('/').to_owned();
        for part in rest {
            linux.push('/');
            linux.push_str(&part);
        }
        if linux.is_empty() {
            linux.push('/');
        }
        Some(linux)
    }

    /// The Windows folder of `path` in the distribution `name`: on a mounted
    /// drive where it is one, else below `\\wsl.localhost`. `None` for a path
    /// that is not absolute and plain.
    #[must_use]
    pub fn to_windows(&self, name: &str, path: &str) -> Option<String> {
        if !path.starts_with('/') || path.contains('\0') {
            return None;
        }
        let parts: Vec<&str> = components(path, false).collect();
        if parts.iter().any(|part| matches!(*part, "." | "..")) {
            return None;
        }
        let mounted = self
            .0
            .iter()
            .filter_map(|mount| {
                let mut rest = parts.iter();
                for expected in components(&mount.point, false) {
                    if *rest.next()? != expected {
                        return None;
                    }
                }
                Some((mount, rest.as_slice()))
            })
            .max_by_key(|(mount, _)| mount.point.len());
        let (mut windows, rest, separator) = match mounted {
            Some((mount, rest)) => {
                let separator = if mount.source.starts_with('/') {
                    '/'
                } else {
                    '\\'
                };
                let source = mount.source.trim_end_matches(separator).to_owned();
                (source, rest, separator)
            }
            None => (format!(r"\\wsl.localhost\{name}"), &parts[..], '\\'),
        };
        for part in rest {
            windows.push(separator);
            windows.push_str(&windows_name(part));
        }
        // A drive's or a share's root.
        if rest.is_empty() {
            windows.push(separator);
        }
        if separator == '\\' {
            windows = crate::winpath::verbatim(&windows).unwrap_or(windows);
        }
        Some(windows)
    }
}

/// The folder to start a shell in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartDirectory {
    /// A path of the distribution, known without its mounts.
    Linux(String),
    /// A Windows path, for `wslpath` to translate there.
    Windows(String),
    /// One that cannot be handed over: the shell starts at home.
    Home,
}

/// How to hand the folder `path` to the shell of the distribution `name`.
#[must_use]
pub fn start_directory(name: &str, path: &str) -> StartDirectory {
    let (directory, linux) = if is_share(path) {
        (Mounts::default().to_linux(name, path), true)
    } else {
        (Some(plain_windows(path)), false)
    };
    match directory {
        Some(directory) if !directory.chars().any(char::is_control) => {
            if linux {
                StartDirectory::Linux(directory)
            } else {
                StartDirectory::Windows(directory)
            }
        }
        _ => StartDirectory::Home,
    }
}

/// A report of the integration of a shell in a distribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The shell's folder at its prompt; `None` for the greeting of a shell
    /// without integration.
    pub directory: Option<String>,
    pub ack: Option<u64>,
    pub status: Option<i32>,
    /// `bash`, `zsh`, `fish` or `other`.
    pub shell: String,
    pub mounts: Mounts,
}

fn percent_decode(text: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            decoded.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

/// The longest report that is read: a path and a table of drive mounts are a
/// few KiB.
const MAX_REPORT: usize = 64 * 1024;

/// A secret for the reports of one shell: see [`parse_report`]. `None` when
/// the system has no random numbers to give.
#[must_use]
pub fn report_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:032x}", u128::from_le_bytes(bytes)))
}

/// What the integration of a shell in a distribution says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// A command starts to run.
    Busy,
    Report(Report),
}

/// Reads `wsl:TOKEN:PATH#lcmd-ack=N&lcmd-status=N&lcmd-shell=S&lcmd-mounts=TABLE`,
/// the path and the table percent-encoded, and `wsl:TOKEN:#lcmd-busy`.
///
/// A report travels as a window title, which is output that anything can
/// produce: a file that is shown, a server reached from the shell. Its mount
/// table says which Windows folders, also on servers, the panel is sent to. So
/// only a report with the `token` of this shell is read at all.
#[must_use]
pub fn parse_report(uri: &str, token: &str) -> Option<Message> {
    let report = uri
        .strip_prefix("wsl:")?
        .strip_prefix(token)?
        .strip_prefix(':')?;
    if token.is_empty() || uri.len() > MAX_REPORT {
        return None;
    }
    if report == "#lcmd-busy" {
        return Some(Message::Busy);
    }
    let (path, fragment) = report.split_once('#')?;
    let value = |key: &str| {
        fragment
            .split('&')
            .find_map(|parameter| parameter.strip_prefix(key)?.strip_prefix('='))
    };
    let directory = if path.is_empty() {
        None
    } else {
        let directory = percent_decode(path)?;
        if !directory.starts_with('/') || directory.contains('\0') {
            return None;
        }
        Some(directory)
    };
    Some(Message::Report(Report {
        directory,
        ack: value("lcmd-ack").and_then(|ack| ack.parse().ok()),
        status: value("lcmd-status").and_then(|status| status.parse().ok()),
        shell: value("lcmd-shell")?.to_owned(),
        mounts: Mounts::parse(
            &value("lcmd-mounts")
                .and_then(percent_decode)
                .unwrap_or_default(),
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines of `/proc/mounts` as WSL 2 and WSL 1 write them.
    const TABLE: &str = "\
none /mnt/wsl tmpfs rw,relatime 0 0
C:\\134 /mnt/c 9p rw,noatime,aname=drvfs;path=C:\\;uid=1000;symlinkroot=/mnt/,cache=5 0 0
D:\\134 /win/d\\040x drvfs rw,noatime,uid=1000 0 0
\\134\\134server\\134share /mnt/z drvfs rw 0 0
drvfsaE /mnt/e virtiofs rw,aname=drvfs;path=E:\\ 0 0
";

    fn mounts() -> Mounts {
        Mounts::parse(TABLE)
    }

    #[test]
    fn the_list_leaves_out_dockers_and_unfinished_distributions() {
        let entry = |name: &str, state, run_oobe| Registered {
            name: name.to_owned(),
            state,
            run_oobe,
        };
        let found = distributions(vec![
            entry("Ubuntu1", Some(1), Some(0)),
            entry("docker-desktop", Some(1), None),
            entry("Docker-Desktop-Data", Some(1), None),
            entry("Half", Some(3), None),
            entry("", Some(1), None),
            entry("--exec", Some(1), None),
            entry("a\nb", Some(1), None),
            entry("Debian", None, Some(1)),
        ]);
        assert_eq!(
            found,
            [
                Distribution {
                    name: "Debian".into(),
                    first_run: true
                },
                Distribution {
                    name: "Ubuntu1".into(),
                    first_run: false
                },
            ]
        );
    }

    #[test]
    fn the_setting_names_a_distribution() {
        assert_eq!(setting_value("Ubuntu"), "wsl:Ubuntu");
        assert_eq!(distribution_in("wsl:Ubuntu"), Some("Ubuntu"));
        assert_eq!(distribution_in("wsl:"), None);
        assert_eq!(distribution_in(r"C:\Windows\System32\wsl.exe"), None);
        assert_eq!(wslenv(None, &["A", "B"]), "A/u:B/u");
        assert_eq!(wslenv(Some("FOO/p:BAR"), &["A"]), "FOO/p:BAR:A/u");
        assert_eq!(wslenv(Some(""), &["A"]), "A/u");
    }

    #[test]
    fn windows_folders_become_paths_of_the_distribution() {
        let linux = |path: &str| mounts().to_linux("Ubuntu", path);
        for (windows, expected) in [
            (r"C:\", "/mnt/c"),
            (r"c:\Users\a b", "/mnt/c/Users/a b"),
            (r"\\?\C:\x.", "/mnt/c/x."),
            ("C:/x", "/mnt/c/x"),
            (r"D:\it's", "/win/d x/it's"),
            (r"E:\y", "/mnt/e/y"),
            (r"\\server\share\dir", "/mnt/z/dir"),
            (
                "C:\\q\u{f022}x\\a\u{f03a}b\\t\u{f009}",
                "/mnt/c/q\"x/a:b/t\t",
            ),
            (r"\\wsl.localhost\Ubuntu", "/"),
            (r"\\WSL.localhost\ubuntu\home\x", "/home/x"),
            (r"\\wsl$\Ubuntu\etc", "/etc"),
            (r"\\?\UNC\wsl.localhost\Ubuntu\home\x.", "/home/x."),
            (
                "\\\\wsl.localhost\\Ubuntu\\tmp\\back\u{f05c}slash",
                "/tmp/back\\slash",
            ),
        ] {
            assert_eq!(linux(windows).as_deref(), Some(expected), "{windows}");
        }
        for unreachable in [
            r"F:\x",
            r"\\other\share",
            r"\\server\shared",
            r"\\wsl.localhost\Ubuntu1\home",
            "relative",
        ] {
            assert_eq!(linux(unreachable), None, "{unreachable}");
        }
        // Automount off: nothing of the drives.
        assert_eq!(Mounts::default().to_linux("Ubuntu", r"C:\x"), None);
    }

    #[test]
    fn paths_of_the_distribution_become_windows_folders() {
        let windows = |path: &str| mounts().to_windows("Ubuntu", path);
        for (linux, expected) in [
            ("/mnt/c", r"C:\"),
            ("/mnt/c/Users/a b", r"C:\Users\a b"),
            ("/win/d x/y", r"D:\y"),
            ("/mnt/c/q\"x", "C:\\q\u{f022}x"),
            ("/mnt/c/dot.", r"\\?\C:\dot."),
            ("/", r"\\wsl.localhost\Ubuntu\"),
            ("/mnt", r"\\wsl.localhost\Ubuntu\mnt"),
            ("/mnt/cc", r"\\wsl.localhost\Ubuntu\mnt\cc"),
            (
                "/home/a:b?*",
                "\\\\wsl.localhost\\Ubuntu\\home\\a\u{f03a}b\u{f03f}\u{f02a}",
            ),
            ("/tmp/space ", r"\\?\UNC\wsl.localhost\Ubuntu\tmp\space "),
        ] {
            assert_eq!(windows(linux).as_deref(), Some(expected), "{linux}");
            assert_eq!(
                mounts().to_linux("Ubuntu", expected).as_deref(),
                Some(linux),
                "{expected}"
            );
        }
        assert_eq!(windows("relative"), None);
        assert_eq!(windows("/a/../b"), None);
    }

    #[test]
    fn the_start_folder_is_handed_over_as_the_shell_can_read_it() {
        let start = |path: &str| start_directory("Ubuntu", path);
        assert_eq!(start(r"\\?\C:\x"), StartDirectory::Windows(r"C:\x".into()));
        assert_eq!(
            start(r"\\wsl.localhost\Ubuntu\home"),
            StartDirectory::Linux("/home".into())
        );
        assert_eq!(start(r"\\wsl.localhost\Other\home"), StartDirectory::Home);
        assert_eq!(start("C:\\a\nb"), StartDirectory::Home);
        assert!(is_share(r"\\wsl$\Ubuntu") && !is_share(r"\\server\share"));
    }

    fn report(uri: &str) -> Option<Report> {
        match parse_report(uri, "t0k")? {
            Message::Report(report) => Some(report),
            Message::Busy => None,
        }
    }

    #[test]
    fn reports_carry_the_folder_the_shell_and_the_mounts() {
        let full = report(
            "wsl:t0k:/mnt/c/a%20b%23#lcmd-ack=3&lcmd-status=1&lcmd-shell=bash\
             &lcmd-mounts=C%3A%5C134%20/mnt/c%20drvfs%20rw%200%200%0A",
        )
        .unwrap();
        assert_eq!(full.directory.as_deref(), Some("/mnt/c/a b#"));
        assert_eq!(
            (full.ack, full.status, full.shell.as_str()),
            (Some(3), Some(1), "bash")
        );
        assert_eq!(
            full.mounts.to_linux("x", r"C:\y").as_deref(),
            Some("/mnt/c/y")
        );
        let hello = report("wsl:t0k:#lcmd-shell=other&lcmd-mounts=").unwrap();
        assert_eq!(hello.directory, None);
        assert_eq!(
            parse_report("wsl:t0k:#lcmd-busy", "t0k"),
            Some(Message::Busy)
        );
        for bad in [
            "file:///tmp",
            "wsl:t0k:/tmp",
            "wsl:t0k:relative#lcmd-shell=bash",
            "wsl:t0k:/a%00#lcmd-shell=bash",
            "wsl:t0k:/a%F#lcmd-shell=bash",
            "wsl:t0k:/a%FF#lcmd-shell=bash",
        ] {
            assert_eq!(parse_report(bad, "t0k"), None, "{bad}");
        }
    }

    #[test]
    fn only_a_report_with_the_token_of_the_shell_is_read() {
        let forged = "/x#lcmd-ack=0&lcmd-shell=bash&lcmd-mounts=\
                      %5C%5Cevil.example%5Cshare%20/x%20drvfs%20rw%200%200%0A";
        for uri in [
            format!("wsl:{forged}"),
            format!("wsl::{forged}"),
            format!("wsl:t0x:{forged}"),
            format!("wsl:t0:{forged}"),
            format!("wsl:t0kk:{forged}"),
            "wsl:#lcmd-busy".to_owned(),
            "wsl:t0x:#lcmd-busy".to_owned(),
            "file:///#lcmd-busy".to_owned(),
        ] {
            assert_eq!(parse_report(&uri, "t0k"), None, "{uri}");
            assert_eq!(parse_report(&uri, ""), None, "{uri}");
        }
        assert_eq!(parse_report(&format!("wsl::{forged}"), ""), None);
    }

    #[test]
    fn a_report_that_is_too_long_is_not_read() {
        let long = format!("wsl:t0k:/{}#lcmd-shell=bash", "a".repeat(MAX_REPORT));
        assert_eq!(parse_report(&long, "t0k"), None);
    }

    #[test]
    fn each_shell_gets_its_own_token() {
        let (first, second) = (report_token().unwrap(), report_token().unwrap());
        assert_eq!(first.len(), 32);
        assert_ne!(first, second);
    }
}
