//! Opens disk images made by real products (Windows, Hyper-V, `VMware`,
//! `VirtualBox`, QEMU) that are not in the repository: a manual check driven by
//! environment variables, ignored by default.
//!
//! `LCMD_SAMPLE_FILES` lists image files (`;`-separated paths). Every sample is
//! opened through `ArchiveVfs`; the whole tree is walked and every file read,
//! printing `SHA256  path  size` per file (compare with `Get-FileHash`), and a
//! line `ERROR` for what cannot be listed or read. With `LCMD_SAMPLE_WRITE=1`
//! `LCMD_SAMPLE_UNPACK=DIR` unpacks every sample into `DIR\<name>` and tests
//! it (the jobs Unpack and Test), printing their outcomes; `LCMD_SAMPLE_PROPS=1`
//! prints the extra properties of every entry; `LCMD_SAMPLE_PASSWORD=TEXT`
//! answers the password questions of the walk and of those jobs;
//! `LCMD_SAMPLE_INFO=1` prints whether each top-level folder is read-only; `LCMD_SAMPLE_PFX=FILE` (with
//! `LCMD_SAMPLE_PFX_PASSWORD`) loads an EFS certificate for the walk. With `LCMD_SAMPLE_WRITE=1`
//! the first writable folder then takes a new folder with a 3 MiB file, a
//! rename and a delete (change copies of the images, not the originals).
//!
//! `cargo test -p lcmd-core --test vdisk_samples -- --ignored --nocapture`
#![allow(clippy::print_stdout, clippy::cast_possible_truncation)]

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::location::ArchivePath;
use lcmd_core::ops::archive::{TestArchive, Unpack};
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::{
    Answer, BasicPlatform, CancelToken, Entry, EntryKind, JobEvent, JobManager, JobQuestion,
    JobState, Location, Operation, Outcome, Password, Vfs, VfsCaps, VfsRegistry, WriteOpts,
};
use sha2::{Digest, Sha256};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn entries(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, String> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })
    .map_err(|error| error.to_string())?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

/// Like `entries`, but answers a password question of `vfs` with
/// `LCMD_SAMPLE_PASSWORD` (printing the outcome) and lists again.
fn unlocked_entries(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<Entry>, String> {
    let mut all = Vec::new();
    let listed = vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    });
    let Err(error) = listed else {
        all.sort_by(|a, b| a.name.cmp(&b.name));
        return Ok(all);
    };
    let (Some(problem), Ok(password)) = (error.password(), std::env::var("LCMD_SAMPLE_PASSWORD"))
    else {
        return Err(error.to_string());
    };
    let locked = problem.archive.clone();
    let checked = vfs.check_password(&locked, &Password::new(&password), &CancelToken::default());
    println!(
        "UNLOCK {locked}: {}",
        checked
            .as_ref()
            .map_or_else(ToString::to_string, |()| "ok".into())
    );
    checked.map_err(|error| error.to_string())?;
    entries(vfs, location)
}

fn digest(vfs: &dyn Vfs, location: &Location) -> Result<String, String> {
    let mut reader = vfs.open_read(location).map_err(|error| error.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let mut hex = String::new();
    for byte in hash.finalize() {
        let _ = write!(hex, "{byte:02X}");
    }
    Ok(hex)
}

fn job(operation: impl Operation + 'static) -> (Vec<String>, Outcome) {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(600)) {
            Ok(JobEvent::Question {
                question, reply, ..
            }) => {
                let password = std::env::var("LCMD_SAMPLE_PASSWORD").ok();
                let answer = match (&question, password) {
                    (
                        JobQuestion::Password { .. } | JobQuestion::VolumePassword { .. },
                        Some(pw),
                    ) => Answer::Password(Password::new(&pw)),
                    _ => Answer::Skip,
                };
                questions.push(format!("{question:?}"));
                let _ = reply.send(answer);
            }
            Ok(JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            }) if event_id == id => return (questions, outcome),
            Ok(_) => {}
            Err(error) => return (questions, Outcome::Failed(error.to_string().into())),
        }
    }
}

fn walk(vfs: &ArchiveVfs, folder: &Location, path: &str, depth: usize) {
    let list = match unlocked_entries(vfs, folder) {
        Ok(list) => list,
        Err(error) => {
            println!("ERROR  {path}/  {error}");
            return;
        }
    };
    for entry in list {
        let name = entry.name.to_string_lossy().into_owned();
        let here = format!("{path}/{name}");
        if std::env::var_os("LCMD_SAMPLE_PROPS").is_some() {
            println!("PROPS  {here}  {:?}", entry.extra);
        }
        match &entry.kind {
            EntryKind::Dir if depth < 12 => {
                println!("DIR    {here}/");
                walk(vfs, &entry.location, &here, depth + 1);
            }
            EntryKind::File => match digest(vfs, &entry.location) {
                Ok(hash) => println!("{hash}  {here}  {}", entry.size.unwrap_or(0)),
                Err(error) => println!("ERROR  {here}  {error}"),
            },
            other => println!("OTHER  {here}  {other:?}"),
        }
    }
}

/// The first folder (depth-first, at most three levels) that takes writes.
fn writable_folder(vfs: &dyn Vfs, folder: &Location, depth: usize) -> Option<Location> {
    let info = vfs.info(folder);
    if info.read_only.is_none() && info.caps.contains(VfsCaps::WRITE | VfsCaps::CREATE_DIR) {
        return Some(folder.clone());
    }
    if depth >= 3 {
        return None;
    }
    for entry in entries(vfs, folder).ok()? {
        if matches!(entry.kind, EntryKind::Dir)
            && let Some(found) = writable_folder(vfs, &entry.location, depth + 1)
        {
            return Some(found);
        }
    }
    None
}

fn change(vfs: &dyn Vfs, root: &Location) {
    let Some(folder) = writable_folder(vfs, root, 0) else {
        println!("WRITE  no writable folder");
        for entry in entries(vfs, root).unwrap_or_default() {
            println!(
                "WRITE  {}: {:?}",
                entry.name.to_string_lossy(),
                vfs.info(&entry.location).read_only
            );
        }
        return;
    };
    let child = |name: &str| {
        let Location::Archive { container, inner } = &folder else {
            unreachable!("archive location")
        };
        at(container, &inner.0.join(name).to_string_lossy())
    };
    let data: Vec<u8> = (0..3 << 20).map(|i: usize| (i * 31 % 251) as u8).collect();
    let steps: [(&str, Result<(), String>); 5] = [
        (
            "mkdir",
            vfs.create_dir(&child("lcmd made"))
                .map_err(|e| e.to_string()),
        ),
        ("write", {
            vfs.open_write(&child("lcmd made/big file.bin"), WriteOpts)
                .map_err(|e| e.to_string())
                .and_then(|mut w| {
                    w.write_all(&data)
                        .and_then(|()| w.flush())
                        .map_err(|e| e.to_string())
                })
        }),
        ("write small", {
            vfs.open_write(&child("small.tmp"), WriteOpts)
                .map_err(|e| e.to_string())
                .and_then(|mut w| {
                    w.write_all(b"small")
                        .and_then(|()| w.flush())
                        .map_err(|e| e.to_string())
                })
        }),
        (
            "rename",
            vfs.rename(&child("small.tmp"), &child("lcmd made/Renamed.txt"))
                .map_err(|e| e.to_string()),
        ),
        (
            "delete",
            vfs.remove(&child("lcmd made/Renamed.txt"), false)
                .map_err(|e| e.to_string()),
        ),
    ];
    for (step, result) in steps {
        println!(
            "WRITE  {step}: {}",
            result.map_or_else(|e| format!("ERROR {e}"), |()| "ok".into())
        );
    }
    let expected: String = Sha256::digest(&data)
        .iter()
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02X}");
            s
        });
    // Read back with a fresh VFS (no cached index), unlocked again.
    let fresh = ArchiveVfs::default();
    if let Err(error) = unlocked_entries(&fresh, &folder) {
        println!("WRITE  read back: ERROR {error}");
        return;
    }
    match digest(&fresh, &child("lcmd made/big file.bin")) {
        Ok(hash) if hash == expected => println!("WRITE  read back: ok"),
        Ok(hash) => println!("WRITE  read back: MISMATCH {hash}"),
        Err(error) => println!("WRITE  read back: ERROR {error}"),
    }
}

#[test]
#[ignore = "manual check on images from real products; see the module comment"]
fn walk_and_change_samples() {
    let Ok(files) = std::env::var("LCMD_SAMPLE_FILES") else {
        println!("set LCMD_SAMPLE_FILES to image paths separated by ';'");
        return;
    };
    let write = std::env::var_os("LCMD_SAMPLE_WRITE").is_some();
    for file in files.split(';').filter(|f| !f.is_empty()) {
        println!("=== {file}");
        let container = Location::local(PathBuf::from(file));
        let vfs = ArchiveVfs::default();
        if let Some(pfx) = std::env::var_os("LCMD_SAMPLE_PFX") {
            let password = std::env::var("LCMD_SAMPLE_PFX_PASSWORD").unwrap_or_default();
            let loaded = std::fs::read(&pfx)
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    vfs.load_certificate(&bytes, &password, &CancelToken::default())
                        .map_err(|e| e.to_string())
                });
            println!("PFX    {loaded:?}");
        }
        let root = at(&container, "");
        let info = vfs.info(&root);
        println!("INFO   read_only={:?}", info.read_only);
        walk(&vfs, &root, "", 0);
        if std::env::var_os("LCMD_SAMPLE_INFO").is_some() {
            for entry in entries(&vfs, &root).unwrap_or_default() {
                println!(
                    "INFO   {}: read_only={:?}",
                    entry.name.to_string_lossy(),
                    vfs.info(&entry.location).read_only
                );
            }
        }
        if let Some(target) = std::env::var_os("LCMD_SAMPLE_UNPACK") {
            let name = PathBuf::from(file)
                .file_name()
                .unwrap_or_default()
                .to_owned();
            let out = PathBuf::from(target).join(name);
            let (questions, outcome) = job(Unpack::new(file, &out));
            println!("UNPACK {outcome:?} questions={questions:?}");
            let (questions, outcome) = job(TestArchive::new(file));
            println!("TEST   {outcome:?} questions={questions:?}");
        }
        if write {
            change(&vfs, &root);
        }
    }
}
