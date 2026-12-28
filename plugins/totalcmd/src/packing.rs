//! Writing archives with a packer plugin (`archive.write`).
//!
//! A plugin changes an archive in place, so it gets a copy of it, at the path lcmd gives for
//! the new one. It takes files from one folder on the disk to one folder in the archive, with
//! the same names in both. [`plan`] sorts the files by that; for those that have another name
//! in the archive, [`stage`] makes a folder in which they have the right one.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{MAIN_SEPARATOR as SEPARATOR, MAIN_SEPARATOR_STR, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lcmd_plugin::archive::{Addition, Change, Target, Write};
use lcmd_plugin::{ErrorCode, ErrorReply, Progress, Request};

use crate::members::member;
use crate::native::system::free_space;
use crate::packer::{self, Archives, Packer};
use crate::text::Text;
use crate::windows_names::{is_possible, to_windows};
use crate::worker::Turn;

/// The most calls of the plugin for files that can be taken from where they are. Each may
/// write the whole archive anew.
const MAX_SETS: usize = 3;
/// How far two times of the same folder may be apart, in seconds.
const SAME_TIME: f64 = 2.0;
const BUFFER: usize = 1024 * 1024;
/// How often lcmd is told that a copy goes on.
const SIGN_OF_LIFE: Duration = Duration::from_secs(1);

/// The files for one call of the plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Set {
    /// Where they go in the archive.
    pub folder: Option<String>,
    /// Where they are, with a separator at the end.
    pub source: String,
    /// With the separators of the system; folders end with one.
    pub names: Vec<Text>,
    pub encrypt: bool,
}

/// The reply about a name the plugin cannot be told, or the archive cannot have.
pub fn impossible_name(name: &str) -> ErrorReply {
    unsupported(format!(
        "The plugin cannot store the name “{name}”: it has characters the plugin does not know."
    ))
}

fn unsupported(text: impl Into<String>) -> ErrorReply {
    ErrorReply::new(ErrorCode::Unsupported, text)
}

/// Answers `archive.write`.
pub fn write(archives: &Archives, write: &mut Write<'_>) -> Result<(), ErrorReply> {
    let mut deletions = Vec::new();
    let mut additions = Vec::new();
    while let Some(change) = write.next_change()? {
        match change {
            Change::Delete(target) => deletions.push(target),
            Change::Add(addition) if addition.link.is_none() => additions.push(addition),
            _ => {
                return Err(unsupported(
                    "The plugin can neither rename nor store links.",
                ));
            }
        }
    }
    let request = write.request;
    let output = write.output().to_owned();
    let path = write.params.output.clone();
    for addition in &mut additions {
        check_name(&addition.name)?;
        if let (Some(drive), Some(path)) = (archives.root_drive, &addition.path) {
            let windows = to_windows(path, drive).ok_or_else(|| {
                unsupported(format!(
                    "“{path}” cannot be packed: its path is too long for the plugin or has \
                     characters that Windows does not allow."
                ))
            })?;
            addition.path = Some(windows);
        }
    }
    if let Some(original) = write.original() {
        copy(request, &original, &output)?;
    } else if additions.is_empty() {
        return Err(unsupported("The plugin cannot make an empty archive."));
    }

    let turn = archives.worker.turn(request)?;
    let packer_path = path.clone();
    let holds_many = turn.run(None, |packer| packer.holds_many())?;
    if !holds_many && !matches!(&additions[..], [only] if !only.folder) {
        return Err(unsupported(
            "An archive of this plugin holds a single file: pack one file at a time.",
        ));
    }
    if !deletions.is_empty() {
        let names = names_to_delete(&turn, &path, &deletions)?;
        turn.run(None, move |packer| packer.delete(&packer_path, &names))??;
    }
    if !additions.is_empty() {
        add(&turn, write, &additions)?;
    }
    if !holds_many {
        check_single(&turn, &path, &additions)?;
    }
    // The plugin closes what it has open.
    drop(turn);
    match fs::symlink_metadata(&output) {
        Ok(file) if file.is_file() => Ok(()),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ if additions.is_empty() => Err(unsupported(
            "The plugin leaves no archive when everything in it is deleted. Delete the archive \
             itself.",
        )),
        _ => {
            let text = "The plugin has written no archive.";
            Err(ErrorReply::new(ErrorCode::Internal, text))
        }
    }
}

/// Whether the plugin can be told this name with the separators of the system, and mean it.
fn check_name(name: &str) -> Result<(), ErrorReply> {
    let is_good = |part: &str| {
        if cfg!(windows) {
            is_possible(part)
        } else {
            // Many plugins take it for a separator on every system.
            !part.contains('\\')
        }
    };
    let plain = |part: &str| !part.is_empty() && part != "." && part != "..";
    if name.split('/').all(|part| plain(part) && is_good(part)) {
        return Ok(());
    }
    Err(unsupported(format!(
        "“{name}” cannot be packed with this plugin: the name has characters that are not \
         allowed there."
    )))
}

/// Adds the files, those with another name in the archive first.
fn add(
    turn: &Turn<'_, Packer>,
    write: &Write<'_>,
    additions: &[Addition],
) -> Result<(), ErrorReply> {
    let plan = plan(additions);
    let output = write.output();
    let mut staging = output.as_os_str().to_owned();
    staging.push(".files");
    let staging = PathBuf::from(staging);
    let mut sets = plan.sets;
    if !plan.staged.is_empty() {
        let staged: Vec<&Addition> = plan.staged.iter().map(|at| &additions[*at]).collect();
        sets.insert(0, stage(write.request, &staging, &staged)?);
    }
    turn.count_to(write.params.size);
    for mut set in sets {
        set.encrypt = write.params.encrypt;
        let path = write.params.output.clone();
        turn.run(None, move |packer| packer.pack(&path, &set))??;
    }
    // What fails goes with the folder of lcmd.
    let _ = fs::remove_dir_all(&staging);
    Ok(())
}

/// How the files get to the plugin.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    /// Those that can stay where they are.
    sets: Vec<Set>,
    /// The places of the others.
    staged: Vec<usize>,
}

/// `name` as the system writes it.
fn native(name: &str) -> String {
    name.replace('/', MAIN_SEPARATOR_STR)
}

/// Which part of the path of a file is the end of its name in the archive: the folder on the
/// disk, with a separator at the end, and the one in the archive, with `/`.
fn split<'a>(path: &'a str, name: &'a str) -> Option<(&'a str, Option<&'a str>)> {
    let is_separator = |c: char| c == '/' || c == SEPARATOR;
    let (mut base, mut folder) = (path, Some(name));
    loop {
        let (before, last) = match folder?.rsplit_once('/') {
            Some((before, last)) => (Some(before), last),
            None => (None, folder?),
        };
        let start = base.trim_end_matches(is_separator).strip_suffix(last);
        let Some(start) = start.filter(|start| start.ends_with(is_separator)) else {
            break;
        };
        (base, folder) = (start, before);
        if folder.is_none() {
            break;
        }
    }
    (base.len() < path.len()).then_some((base, folder))
}

/// Sorts the files by the folder they come from and the one they go to.
fn plan(additions: &[Addition]) -> Plan {
    type Key<'a> = (&'a str, Option<&'a str>);
    let mut groups: BTreeMap<Key<'_>, (u64, Vec<usize>)> = BTreeMap::new();
    let mut staged = BTreeSet::new();
    for (place, addition) in additions.iter().enumerate() {
        let path = addition.path.as_deref();
        // A plugin may store a link as such.
        let is_plain = |path: &&str| fs::symlink_metadata(path).is_ok_and(|found| found.is_file());
        let key = path
            .filter(is_plain)
            .and_then(|path| split(path, &addition.name));
        if let Some(key) = key {
            let group = groups.entry(key).or_default();
            group.0 = group.0.saturating_add(addition.size.unwrap_or(0));
            group.1.push(place);
        } else if !addition.folder {
            staged.insert(place);
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    // The largest need not be copied.
    groups.sort_by_key(|(_, (size, _))| std::cmp::Reverse(*size));
    for (_, (_, places)) in groups.drain(MAX_SETS.min(groups.len())..) {
        staged.extend(places);
    }
    // A folder goes with files whose own folder has the same one.
    for (place, addition) in additions.iter().enumerate().filter(|(_, new)| new.folder) {
        let group = groups.iter_mut().find(|((base, folder), _)| {
            inside(&addition.name, *folder).is_some_and(|name| {
                is_same_folder(&Path::new(base).join(native(name)), addition.modified)
            })
        });
        match group {
            Some((_, (_, places))) => places.push(place),
            None => {
                staged.insert(place);
            }
        }
    }
    let sets = groups.into_iter().map(|((base, folder), (_, mut places))| {
        // As lcmd sent them: a folder before what is in it.
        places.sort_unstable();
        let names = places.iter().filter_map(|place| {
            let addition = &additions[*place];
            let name = inside(&addition.name, folder)?;
            Some(listed(name, addition.folder))
        });
        Set {
            folder: folder.map(native),
            source: base.to_owned(),
            names: names.collect(),
            encrypt: false,
        }
    });
    Plan {
        sets: sets.collect(),
        staged: staged.into_iter().collect(),
    }
}

/// `name` without the folder it is in.
fn inside<'a>(name: &'a str, folder: Option<&str>) -> Option<&'a str> {
    match folder {
        Some(folder) => name.strip_prefix(folder)?.strip_prefix('/'),
        None => Some(name),
    }
}

/// A name for the list of the plugin.
fn listed(name: &str, is_folder: bool) -> Text {
    let mut name = native(name);
    if is_folder {
        name.push(SEPARATOR);
    }
    Text::Unicode(name)
}

/// Whether there is the folder lcmd means, as far as that can be told.
fn is_same_folder(path: &Path, modified: Option<f64>) -> bool {
    let Ok(found) = fs::symlink_metadata(path) else {
        return false;
    };
    let same_time = modified.is_none_or(|modified| {
        let found = found
            .modified()
            .ok()
            .map(|time| match time.duration_since(UNIX_EPOCH) {
                Ok(after) => after.as_secs_f64(),
                Err(before) => -before.duration().as_secs_f64(),
            });
        found.is_some_and(|found| (found - modified).abs() < SAME_TIME)
    });
    found.is_dir() && same_time
}

/// Makes a folder at `root` in which the files have their names in the archive: as further
/// names of the same files where the system can do that, else as copies.
fn stage(request: &Request, root: &Path, files: &[&Addition]) -> Result<Set, ErrorReply> {
    fs::create_dir(root)?;
    let mut names = Vec::new();
    for file in files {
        request.check_cancelled()?;
        let target = root.join(native(&file.name));
        if file.folder {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let path = file.path.as_deref().unwrap_or_default();
            // The file a link leads to.
            let real = fs::canonicalize(path)?;
            match fs::hard_link(&real, &target) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(unsupported(format!(
                        "“{}” cannot be packed together with a file whose name differs only in \
                         upper and lower case.",
                        file.name
                    )));
                }
                Err(_) => copy_with_times(request, &real, &target)?,
            }
        }
        names.push(listed(&file.name, file.folder));
    }
    // What was put into them has changed the times of the folders.
    for file in files.iter().rev().filter(|file| file.folder) {
        if let Some(time) = file.modified.and_then(time) {
            // The time is not worth an error.
            let _ = set_time(&root.join(native(&file.name)), time);
        }
    }
    let mut source = root.to_str().unwrap_or_default().to_owned();
    source.push(SEPARATOR);
    Ok(Set {
        folder: None,
        source,
        names,
        encrypt: false,
    })
}

fn time(seconds: f64) -> Option<SystemTime> {
    let distance = Duration::try_from_secs_f64(seconds.abs()).ok()?;
    if seconds < 0.0 {
        UNIX_EPOCH.checked_sub(distance)
    } else {
        UNIX_EPOCH.checked_add(distance)
    }
}

fn copy_with_times(request: &Request, from: &Path, to: &Path) -> Result<(), ErrorReply> {
    copy(request, from, to)?;
    let original = fs::metadata(from)?;
    if let Ok(modified) = original.modified() {
        let _ = set_time(to, modified);
    }
    // Some plugins store the mode, too.
    let _ = fs::set_permissions(to, original.permissions());
    Ok(())
}

/// Copies the contents of a file to a new one, unless there is too little room.
fn copy(request: &Request, from: &Path, to: &Path) -> Result<(), ErrorReply> {
    let mut source = File::open(from)?;
    let size = source.metadata()?.len();
    let free = to.parent().and_then(free_space);
    if free.is_some_and(|free| free < size) {
        return Err(io::Error::from(io::ErrorKind::StorageFull).into());
    }
    let mut target = File::create_new(to)?;
    let mut buffer = vec![0; BUFFER];
    let mut told = Instant::now();
    loop {
        request.check_cancelled()?;
        if told.elapsed() >= SIGN_OF_LIFE {
            told = Instant::now();
            request.progress(Progress::default())?;
        }
        match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => target.write_all(&buffer[..count])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// The names of members as the plugin gives them, from the list of the archive at `path`: a
/// folder stands for everything in it.
fn names_to_delete(
    turn: &Turn<'_, Packer>,
    path: &str,
    targets: &[Target],
) -> Result<Vec<Text>, ErrorReply> {
    let headers = packer::headers(turn, path)?;
    let mut by_place = HashMap::new();
    let mut folders = HashMap::new();
    for (place, header) in headers {
        let Some(member) = member(place, &header) else {
            continue;
        };
        if let Some(name) = member.name.filter(|_| member.folder) {
            folders.insert(name, header.name);
        } else {
            by_place.insert(place, header.name);
        }
    }
    let gone: HashSet<&str> = targets
        .iter()
        .filter(|target| target.folder)
        .map(|target| target.name.as_str())
        .collect();
    let goes_with_folder = |name: &str| {
        name.match_indices('/')
            .any(|(at, _)| gone.contains(&name[..at]))
    };
    let mut names = Vec::new();
    for target in targets
        .iter()
        .filter(|target| !goes_with_folder(&target.name))
    {
        let place = target.id.as_ref().and_then(|id| id.parse::<u64>().ok());
        let name = match place {
            _ if target.folder => folders.remove(&target.name).map(everything_in),
            Some(place) => by_place.remove(&place),
            None => None,
        };
        names.push(name.ok_or_else(|| {
            let text = format!("“{}” is no longer in the archive.", target.name);
            ErrorReply::new(ErrorCode::NotFound, text)
        })?);
    }
    Ok(names)
}

/// The name of a folder as the interface wants it for deleting.
fn everything_in(folder: Text) -> Text {
    match folder {
        Text::Unicode(name) => {
            let name = name.trim_end_matches(['/', '\\']);
            Text::Unicode(format!("{name}{SEPARATOR}*.*"))
        }
        Text::Bytes(mut name) => {
            while matches!(name.last(), Some(b'/' | b'\\')) {
                name.pop();
            }
            name.extend([SEPARATOR as u8, b'*', b'.', b'*']);
            Text::Bytes(name)
        }
    }
}

/// A plugin for single files has nowhere to store the name: it lists the file under the name
/// of the archive.
fn check_single(
    turn: &Turn<'_, Packer>,
    path: &str,
    additions: &[Addition],
) -> Result<(), ErrorReply> {
    let headers = packer::headers(turn, path)?;
    let listed = headers
        .iter()
        .find_map(|(place, header)| member(*place, header)?.name);
    match (listed, additions) {
        (Some(listed), [only]) if listed != only.name => Err(unsupported(format!(
            "An archive of this plugin names the file in it after itself, here “{listed}” instead \
             of “{}”. Give the archive the name of the file, with the ending of the plugin.",
            only.name
        ))),
        _ => Ok(()),
    }
}

/// Gives a file or a folder this time of its last change.
fn set_time(path: &Path, time: SystemTime) -> io::Result<()> {
    let mut options = File::options();
    #[cfg(unix)]
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const WRITE_ATTRIBUTES: u32 = 0x100;
        /// Without it a folder cannot be opened.
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options.access_mode(WRITE_ATTRIBUTES);
        options.custom_flags(BACKUP_SEMANTICS);
    }
    options.open(path)?.set_modified(time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_and_a_name_have_a_common_end() {
        for (path, name, expected) in [
            ("/a/b/c", "c", Some(("/a/b/", None))),
            ("/a/b/c", "b/c", Some(("/a/", None))),
            ("/a/b/c", "x/c", Some(("/a/b/", Some("x")))),
            ("/a/b/c", "x/y/b/c", Some(("/a/", Some("x/y")))),
            ("/a/b/c", "x/a/b/c", Some(("/", Some("x")))),
            ("/c", "a/b/c", Some(("/", Some("a/b")))),
            ("/a/bb/c", "b/c", Some(("/a/bb/", Some("b")))),
            ("/a/b/c", "d", None),
            ("/a/b/cc", "c", None),
            ("c", "c", None),
        ] {
            assert_eq!(split(path, name), expected, "{path} {name}");
        }
        #[cfg(windows)]
        assert_eq!(split("C:\\a\\b\\c", "x/b/c"), Some(("C:\\a\\", Some("x"))));
    }

    #[test]
    fn files_stay_where_they_are_when_their_names_fit() {
        let root = lcmd_vfs::temp::dir("lcmd-tc").unwrap();
        let file = |path: &str, name: &str| {
            let path = root.path().join(native(path));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "x").unwrap();
            Addition {
                name: name.into(),
                path: Some(path.to_str().unwrap().to_owned()),
                size: Some(1),
                ..Addition::default()
            }
        };
        let folder = |name: &str, modified: f64| Addition {
            name: name.into(),
            folder: true,
            modified: Some(modified),
            ..Addition::default()
        };
        let files = [file("src/a", "src/a"), file("src/sub/b", "src/sub/b")];
        let time = |path: &str| {
            let time = fs::metadata(root.path().join(path)).unwrap().modified();
            let time = time.unwrap().duration_since(UNIX_EPOCH).unwrap();
            time.as_secs_f64()
        };
        let [first, second] = files;
        let additions = [
            folder("src", time("src")),
            first,
            // Another one of this name, as of a folder that was renamed in the archive.
            folder("src/sub", time("src/sub") - 60.0),
            second,
            file("old", "new"),
            folder("nowhere", 0.0),
            file("other/c", "to/c"),
        ];
        let plan = plan(&additions);
        assert_eq!(plan.staged, [2, 4, 5]);
        let mut sets = plan.sets;
        sets.sort_by_key(|set| set.names.len());
        let texts = |names: &[&str]| -> Vec<Text> {
            let native = |name: &&str| Text::Unicode(native(name));
            names.iter().map(native).collect()
        };
        let base = |path: &str| format!("{}{SEPARATOR}", root.path().join(path).display());
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0].names, texts(&["c"]));
        assert_eq!(sets[0].folder.as_deref(), Some("to"));
        assert_eq!(sets[0].source, base("other"));
        assert_eq!(sets[1].names, texts(&["src/", "src/a", "src/sub/b"]));
        assert_eq!(sets[1].folder, None);
        // More places than the plugin is called for.
        let many: Vec<Addition> = (0..6)
            .map(|n| file(&format!("d{n}/x"), &format!("e{n}/x")))
            .collect();
        let plan = self::plan(&many);
        assert_eq!(
            (plan.sets.len(), plan.staged.len()),
            (MAX_SETS, 6 - MAX_SETS)
        );
    }

    #[test]
    fn names_the_plugin_could_misread_are_refused() {
        for good in ["a", "a/b c/Żółw", ".a/com10"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "/", "a//b", "a/../b", ".", "/a", "a/", "a\\b"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        for name in ["a:b", "nul", "a.", "a?/b"] {
            assert_eq!(check_name(name).is_err(), cfg!(windows), "{name}");
        }
    }

    #[test]
    fn a_folder_is_deleted_with_what_is_in_it() {
        let end = format!("{SEPARATOR}*.*");
        for name in ["a", "a/", "a\\"] {
            let found = everything_in(Text::Unicode(name.into()));
            assert_eq!(found, Text::Unicode(format!("a{end}")));
        }
        let found = everything_in(Text::Bytes(b"\xff/".to_vec()));
        assert_eq!(found, Text::Bytes([b"\xff", end.as_bytes()].concat()));
    }
}
