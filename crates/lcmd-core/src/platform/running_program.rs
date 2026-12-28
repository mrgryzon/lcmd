//! The name of a program that runs in a terminal, to say what closing it
//! would stop. Only the name is read, never the arguments, which can hold a
//! password. Reading it never waits for a disk or a server.

/// The name of the process `pid`. `None` when it cannot be told.
#[cfg(target_os = "linux")]
#[must_use]
pub fn name(pid: i32) -> Option<String> {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let comm = comm.trim_end_matches('\n');
    // The kernel keeps 15 bytes: a longer name is that of the file.
    let file = (comm.len() >= 15)
        .then(|| std::fs::read_link(format!("/proc/{pid}/exe")).ok())
        .flatten();
    let full = file
        .as_deref()
        .and_then(std::path::Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
        .filter(|full| full.starts_with(comm));
    printable(full.unwrap_or(comm))
}

/// The name of a program that the process `parent` started and that still
/// runs, without `.exe`. Windows has no foreground process: the last one
/// listed is named.
#[cfg(windows)]
#[must_use]
pub fn child_name(parent: u32) -> Option<String> {
    use winsafe::{self as w, co};

    let mut list = w::HPROCESSLIST::CreateToolhelp32Snapshot(co::TH32CS::SNAPPROCESS, None).ok()?;
    let mut found = None;
    for entry in list.iter_processes() {
        let Ok(entry) = entry else {
            break;
        };
        if entry.th32ParentProcessID == parent && entry.th32ProcessID != parent {
            found = Some(entry.szExeFile());
        }
    }
    let found = found?;
    let stem = found
        .len()
        .checked_sub(4)
        .and_then(|end| found.split_at_checked(end))
        .filter(|(_, extension)| extension.eq_ignore_ascii_case(".exe"))
        .map_or(found.as_str(), |(stem, _)| stem);
    printable(stem)
}

/// A name a process chose itself, safe to put into a sentence.
#[cfg(any(target_os = "linux", windows))]
fn printable(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_named_without_its_arguments() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        // Until it has started, it has the name of its parent.
        let started = std::time::Instant::now();
        while name(pid).as_deref() != Some("sleep") && started.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(name(pid).as_deref(), Some("sleep"));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(name(pid), None);
    }

    #[test]
    fn control_characters_stay_out() {
        assert_eq!(printable("a\u{1b}[1mb\n").as_deref(), Some("a[1mb"));
        assert_eq!(printable("\n"), None);
    }
}
