use std::fs;
use std::path::Path;
use std::time::Instant;

use super::sweep::sweep_at;
use super::*;

const PID: u32 = 4711;
const DAY: u64 = 24 * 60 * 60;

fn run(id: &str, pid: u32) -> RunInfo {
    RunInfo {
        id: id.to_owned(),
        pid,
        started: 1_000,
        version: "1.2.3".to_owned(),
        boot: "abc".to_owned(),
    }
}

/// A folder with the notes in one part and the user's files in the other.
struct World {
    root: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("files")).unwrap();
        Self { root }
    }

    fn notes(&self) -> PathBuf {
        self.root.path().join(DIR_NAME)
    }

    fn files(&self) -> PathBuf {
        fs::canonicalize(self.root.path().join("files")).unwrap()
    }

    fn part(&self) -> PathBuf {
        let path = self.files().join(format!("film.mkv.lcmd-part-{PID}-1"));
        fs::write(&path, b"half").unwrap();
        path
    }

    /// The notes of a run that is over.
    fn ended(&self, notes: &[Note]) {
        let mut text = run("1-4711-1", PID).to_text();
        for note in notes {
            text.push_str(&serde_json::to_string(note).unwrap());
            text.push('\n');
        }
        text.push_str(".\n");
        drop(create_locked(&self.notes(), "1-4711-1", NOTES, &text).unwrap());
    }

    fn sweep(&self) -> Found {
        sweep_at(&self.notes(), "2-2-2", seconds_now())
    }

    fn note_files(&self) -> usize {
        fs::read_dir(self.notes()).map_or(0, Iterator::count)
    }
}

fn note(path: &Path) -> Note {
    describe(&Location::local(path), &Kind::Part).unwrap()
}

fn left(found: &Found, path: &Path) {
    assert!(found.removed.is_empty(), "{found:?}");
    assert_eq!(found.left.len(), 1, "{found:?}");
    assert_eq!(
        found.left[0].location,
        Location::local(crate::platform::winpath::plain(path))
    );
}

#[test]
fn an_unfinished_file_of_a_run_that_is_over_is_removed_once() {
    let world = World::new();
    let part = world.part();
    let other = world.files().join("film.mkv");
    fs::write(&other, b"old").unwrap();
    world.ended(&[note(&part)]);
    let found = world.sweep();
    assert_eq!(found.removed, [crate::platform::winpath::plain(&part)]);
    assert!(found.interrupted && found.left.is_empty());
    assert!(!part.exists() && other.exists());
    assert_eq!(world.note_files(), 0);
    assert!(world.sweep().is_empty());
}

#[test]
fn the_files_of_an_lcmd_that_still_runs_are_left_alone() {
    let world = World::new();
    let part = world.part();
    let notes = Notes::new(world.notes(), run("1-4711-1", PID));
    let guard = notes.add(vec![(Location::local(&part), Kind::Part)]);
    notes.write_down_new();
    assert_eq!(world.note_files(), 1);
    assert!(world.sweep().is_empty());
    assert!(part.exists());
    // It is not over for itself either.
    assert!(sweep_at(&world.notes(), "1-4711-1", seconds_now()).is_empty());
    // Ended without a word: the lock goes with the process.
    notes.lock().file = NoteFile::None;
    assert_eq!(world.sweep().removed.len(), 1);
    assert!(!part.exists());
    drop(guard);
}

#[test]
fn another_file_under_the_noted_name_stays() {
    let world = World::new();
    let part = world.part();
    let noted = note(&part);
    // Kept under another name, so that its number is not used again.
    fs::rename(&part, world.files().join("kept")).unwrap();
    fs::write(&part, b"mine").unwrap();
    world.ended(&[noted]);
    left(&world.sweep(), &part);
    assert_eq!(fs::read(&part).unwrap(), b"mine");
    assert_eq!(world.note_files(), 0);
}

#[test]
fn a_file_whose_number_is_used_again_stays() {
    let world = World::new();
    let part = world.part();
    let mut noted = note(&part);
    let Place::Local {
        identity: Some(identity),
        ..
    } = &mut noted.place
    else {
        panic!("{noted:?}");
    };
    // The same number, made at another time.
    let Some(born) = &mut identity.born else {
        eprintln!("skipped: this file system does not say when a file was made");
        return;
    };
    *born -= 1;
    world.ended(&[noted]);
    left(&world.sweep(), &part);
    assert!(part.exists());
}

#[test]
fn what_could_not_be_looked_at_stays() {
    let world = World::new();
    let part = world.part();
    let mut noted = note(&part);
    if let Place::Local { identity, .. } = &mut noted.place {
        *identity = None;
    }
    world.ended(&[noted]);
    left(&world.sweep(), &part);
    assert!(part.exists());
}

#[test]
fn a_disk_with_another_device_number_is_known_by_its_own() {
    let world = World::new();
    let part = world.part();
    let (mut again, mut foreign) = (note(&part), note(&part));
    for (note, system) in [(&mut again, None), (&mut foreign, Some(1))] {
        let Place::Local {
            identity: Some(identity),
            ..
        } = &mut note.place
        else {
            panic!("{note:?}");
        };
        identity.device ^= 0x1000;
        identity.system = system.unwrap_or(identity.system);
    }
    world.ended(&[foreign]);
    left(&world.sweep(), &part);
    if matches!(&again.place, Place::Local { identity: Some(id), .. } if id.system != 0) {
        world.ended(&[again]);
        assert_eq!(world.sweep().removed.len(), 1);
    }
}

#[cfg(unix)]
#[test]
fn a_link_in_the_place_of_the_file_or_its_folder_is_not_followed() {
    use std::os::unix::fs::symlink;
    let world = World::new();
    let part = world.part();
    let noted = note(&part);
    let elsewhere = world.root.path().join("elsewhere");
    fs::rename(&part, &elsewhere).unwrap();
    symlink(&elsewhere, &part).unwrap();
    world.ended(std::slice::from_ref(&noted));
    left(&world.sweep(), &part);
    assert!(elsewhere.exists() && part.is_symlink());

    // The very file, but the folder is reached through a link now.
    fs::remove_file(&part).unwrap();
    fs::rename(&elsewhere, &part).unwrap();
    let (files, moved) = (world.files(), world.root.path().join("moved"));
    fs::rename(&files, &moved).unwrap();
    symlink(&moved, &files).unwrap();
    world.ended(std::slice::from_ref(&noted));
    left(&world.sweep(), &part);
    assert!(part.exists());

    // Another folder in its place.
    fs::remove_file(&files).unwrap();
    fs::create_dir(&files).unwrap();
    fs::write(&part, b"mine").unwrap();
    world.ended(&[noted]);
    left(&world.sweep(), &part);
    assert_eq!(fs::read(&part).unwrap(), b"mine");
}

#[test]
fn what_is_gone_is_not_mentioned() {
    let world = World::new();
    let part = world.part();
    let noted = note(&part);
    fs::remove_file(&part).unwrap();
    world.ended(std::slice::from_ref(&noted));
    assert!(world.sweep().is_empty());
    assert_eq!(world.note_files(), 0);
    fs::remove_dir(world.files()).unwrap();
    world.ended(&[noted]);
    assert!(world.sweep().is_empty());
    assert_eq!(world.note_files(), 0);
}

/// `note` as if made while another disk was mounted there.
fn away(mut note: Note) -> Note {
    let Place::Local {
        file_system: Some(system),
        ..
    } = &mut note.place
    else {
        panic!("{note:?}");
    };
    system.device ^= 0x1000;
    system.id ^= 0x1000;
    note
}

#[test]
fn a_disk_that_is_away_is_waited_for_at_most_thirty_days() {
    let world = World::new();
    let part = world.part();
    let noted = note(&part);
    world.ended(&[away(noted.clone()), noted.clone()]);
    // The one is done, the other waits; also where the file seems to be there.
    assert_eq!(world.sweep().removed.len(), 1);
    assert_eq!(world.note_files(), 1);
    fs::write(&part, b"on another disk").unwrap();
    assert!(world.sweep().is_empty());
    assert!(part.exists());
    let after = |days: u64| sweep_at(&world.notes(), "2-2-2", noted.noted + days * DAY);
    assert!(after(30).is_empty());
    assert_eq!(world.note_files(), 1);
    assert!(after(31).is_empty());
    assert_eq!(world.note_files(), 0);
    assert!(part.exists());
}

#[test]
fn only_names_of_that_process_are_removed() {
    let world = World::new();
    for name in [
        "film.mkv",
        "film.mkv.lcmd-part-4712-1",
        "film.mkv.lcmd-part-47110-1",
        "film.mkv.lcmd-part-4711-",
        "film.mkv.lcmd-part-4711",
        "film.mkv.lcmd-part-4711-1.txt",
        "film.mkv.lcmd-part-4711-1 (copy)",
        ".lcmd-save-4711-1",
    ] {
        let path = world.files().join(name);
        fs::write(&path, b"mine").unwrap();
        world.ended(&[note(&path)]);
        left(&world.sweep(), &path);
        assert!(path.exists(), "{name}");
        fs::remove_file(path).unwrap();
    }
    for name in [
        "film.mkv.lcmd-part-4711-1",
        ".film.mkv.lcmd-part-4711-1-0",
        ".lcmd-part-4711-x7Zq1a",
        "a.lcmd-part-1-1.lcmd-part-4711-1",
    ] {
        let path = world.files().join(name);
        fs::write(&path, b"half").unwrap();
        world.ended(&[note(&path)]);
        assert_eq!(world.sweep().removed.len(), 1, "{name}");
        assert!(!path.exists(), "{name}");
    }
}

#[test]
fn a_folder_of_a_job_goes_only_with_nothing_but_files_in_it() {
    let world = World::new();
    let folder = world.files().join(format!(".lcmd-part-{PID}-abc"));
    let make = || {
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.7z.001"), b"half").unwrap();
        fs::write(folder.join("a.7z.002"), b"half").unwrap();
        describe(&Location::local(&folder), &Kind::PartFolder).unwrap()
    };
    let noted = make();
    // Noted as a file: something is wrong.
    world.ended(&[note(&folder)]);
    left(&world.sweep(), &folder);
    fs::create_dir(folder.join("mine")).unwrap();
    world.ended(std::slice::from_ref(&noted));
    left(&world.sweep(), &folder);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 3);
    fs::remove_dir(folder.join("mine")).unwrap();
    world.ended(&[noted]);
    assert_eq!(world.sweep().removed.len(), 1);
    assert!(!folder.exists());
    // A file under the name of the folder.
    let noted = make();
    fs::remove_dir_all(&folder).unwrap();
    fs::write(&folder, b"mine").unwrap();
    world.ended(&[noted]);
    left(&world.sweep(), &folder);
    assert!(folder.exists());
}

#[test]
fn what_was_renamed_aside_gets_its_name_back_and_is_never_removed() {
    let world = World::new();
    let name = world.files().join("letter.txt");
    for temp in [
        format!(".lcmd-rename-{PID}-0-0"),
        format!(".letter.txt.lcmd-part-{PID}-1-1"),
        "letter.txt.lcmd-old".to_owned(),
        "letter.txt.lcmd-old-2".to_owned(),
    ] {
        let temp = world.files().join(temp);
        fs::write(&name, b"the only one").unwrap();
        let notes = Notes::new(world.notes(), run("1-4711-1", PID));
        let guard = notes.set_aside([(&Location::local(&name), &Location::local(&temp))]);
        // Written down before it is renamed.
        assert_eq!(world.note_files(), 1);
        fs::rename(&name, &temp).unwrap();
        notes.lock().file = NoteFile::None;
        let found = world.sweep();
        assert_eq!(found.restored, [crate::platform::winpath::plain(&name)]);
        assert_eq!(fs::read(&name).unwrap(), b"the only one");
        assert!(!temp.exists() && found.interrupted);
        drop(guard);

        // The name is taken: both stay.
        let kind = Kind::Aside {
            name: "letter.txt".into(),
        };
        fs::rename(&name, &temp).unwrap();
        fs::write(&name, b"another").unwrap();
        world.ended(&[describe(&Location::local(&temp), &kind).unwrap()]);
        let found = world.sweep();
        left(&found, &temp);
        assert!(found.left[0].reason.contains("letter.txt"));
        assert_eq!(fs::read(&temp).unwrap(), b"the only one");
        assert_eq!(fs::read(&name).unwrap(), b"another");
        fs::remove_file(&temp).unwrap();
    }
    // A name that leads elsewhere.
    let temp = world.files().join("letter.txt.lcmd-old");
    fs::write(&temp, b"the only one").unwrap();
    let kind = Kind::Aside {
        name: "../letter.txt".into(),
    };
    world.ended(&[describe(&Location::local(&temp), &kind).unwrap()]);
    left(&world.sweep(), &temp);
    assert!(temp.exists());
}

#[test]
fn a_file_on_a_server_is_only_named() {
    let world = World::new();
    let place = Location::Remote {
        uri: "sftp://ann@host/a/.film.mkv.lcmd-part-4711-1-0".to_owned(),
    };
    world.ended(&[describe(&place, &Kind::Part).unwrap()]);
    let found = world.sweep();
    assert_eq!(found.left.len(), 1);
    assert_eq!(found.left[0].location, place);
    assert_eq!(world.note_files(), 0);
    #[cfg(target_os = "linux")]
    for (kind, remote) in [
        ("ext4", false),
        ("btrfs", false),
        ("vfat", false),
        ("fuseblk", false),
        ("cifs", true),
        ("nfs4", true),
        ("fuse.sshfs", true),
        ("fuse.gvfsd-fuse", true),
    ] {
        assert_eq!(is_remote_type(kind), remote, "{kind}");
    }
}

#[test]
fn damaged_notes_and_foreign_files_do_no_harm() {
    let world = World::new();
    let part = world.part();
    world.ended(&[]);
    let file = world.notes().join("1-4711-1.notes");
    let head = run("1-4711-1", PID).to_text();
    let line = serde_json::to_string(&note(&part)).unwrap();
    for text in [
        String::new(),
        "\u{0}\u{0}\u{0}".to_owned(),
        format!("{head}{}", &line[..line.len() / 2]),
        // What follows the end is of an older list.
        format!("{head}.\n{line}\n.\n"),
        // No run: nobody knows whose it was.
        format!("{line}\n.\n"),
    ] {
        fs::write(&file, text).unwrap();
        assert!(world.sweep().is_empty());
        assert!(!file.exists() && part.exists());
    }
    // A list cut short is good up to there.
    fs::write(&file, format!("{head}{line}\n{}", &line[..10])).unwrap();
    fs::write(world.notes().join("readme"), "mine").unwrap();
    assert_eq!(world.sweep().removed.len(), 1);
    assert_eq!(world.note_files(), 1);
}

#[test]
fn only_what_lasts_is_noted_and_struck_out_with_its_guard() {
    let world = World::new();
    let notes = Notes::new(world.notes(), run("1-4711-1", PID));
    let part = world.part();
    let place = Location::local(&part);
    let listed = || {
        let mut text = String::new();
        // By its own handle: Windows lets nobody else read a locked file.
        if let NoteFile::Open(path, file) = &mut notes.lock().file {
            assert_eq!(*path, world.notes().join("1-4711-1.notes"));
            file.seek(SeekFrom::Start(0)).unwrap();
            io::Read::read_to_string(file, &mut text).unwrap();
        }
        text.lines()
            .take_while(|line| *line != END)
            .filter(|line| line.starts_with('{'))
            .count()
    };
    drop(notes.add(vec![(place.clone(), Kind::Part)]));
    assert_eq!(world.note_files(), 0);

    // By the thread, without being told.
    let guard = notes.add(vec![(place.clone(), Kind::Part)]);
    let begin = Instant::now();
    while listed() == 0 {
        assert!(begin.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(guard);
    assert_eq!(listed(), 0);

    // The job could not remove it: noted beyond its guard, until it is gone.
    let guard = notes.add(vec![(place.clone(), Kind::Part)]);
    notes.write_down_new();
    notes.settle(&place, false);
    drop(guard);
    assert_eq!(listed(), 1);
    notes.finish();
    assert_eq!(world.note_files(), 1);
    notes.settle(&place, true);
    assert_eq!(listed(), 0);
    notes.finish();
    assert_eq!(world.note_files(), 0);

    // The user was told of it then: no run was interrupted.
    let mut told = note(&part);
    told.told = true;
    world.ended(&[told]);
    let found = world.sweep();
    assert!(!found.interrupted && found.removed.len() == 1);
}
