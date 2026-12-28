//! The file systems of the test plugin: a local folder, and faults on request. The
//! fields of a connection say what it does:
//!
//! - `root`: the folder;
//! - `log`: a file that gets `+method path` when a request starts and `-method path`
//!   when it ends;
//! - `login`: the password that is needed; `logins`: passwords that are asked for with a
//!   key, as `key=password;key=password`; `certificate`: asks about this one;
//! - `fault`: `<method>:<what>`, where the method is without `filesystem.`; what is
//!   `crash`, `hang`, `fail`, `lost`, `leak` (the password in the error and on
//!   standard error), `denied`, `exists`, `missing`, `unsupported` (that error code with a
//!   sentence), and for some methods `short`, `long`, `lie` (about the length),
//!   `partial` and `stored` (a write that is only answered once it is cancelled),
//!   `middle` (crash in the middle), `endless`, `empty`.
//!
//! A folder with a file `.entries.json` is listed with what is in that file. The file
//! system `own` has no fields and shows the folder `own` of the plugin's folder.
//! `tests/python/test_plugin.py` does the same.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use lcmd_plugin::filesystem::{
    self, Ability, Entry, EntrySender, FileSystems, Input, Output, Space, Target,
};
use lcmd_plugin::{AskChoice, ErrorCode, ErrorReply, Request, Value, from_value, json};

use super::sleep_for_ever;

#[derive(Default)]
pub struct Places {
    /// By connection and key.
    logged_in: Mutex<HashSet<(String, Option<String>)>>,
}

pub fn call(
    places: &Places,
    request: &Request,
    method: &str,
    params: Value,
) -> Result<Value, ErrorReply> {
    let log = params["connection"]["settings"]["log"]
        .as_str()
        .map(str::to_owned);
    let line = format!(
        "{} {}",
        method.trim_start_matches("filesystem."),
        params["path"].as_str().unwrap_or_default()
    );
    let write = |sign| {
        if let Some(log) = &log {
            let mut log = File::options().append(true).create(true).open(log).unwrap();
            log.write_all(format!("{sign}{line}\n").as_bytes()).unwrap();
        }
    };
    write('+');
    let answer = filesystem::call(places, request, method, params);
    write('-');
    answer
}

fn path(target: &Target<'_>, path: &str) -> PathBuf {
    let root = if target.place.scheme == "own" {
        "own"
    } else {
        target.text("root")
    };
    Path::new(root).join(path.trim_start_matches('/'))
}

fn here(target: &Target<'_>) -> PathBuf {
    path(target, &target.path)
}

fn fault<'a>(target: &'a Target<'_>, method: &str) -> &'a str {
    target
        .text("fault")
        .split_once(':')
        .filter(|(name, _)| *name == method)
        .map_or("", |(_, what)| what)
}

fn crash() -> ! {
    eprintln!("the place made me crash");
    std::process::exit(3);
}

fn entry(path: &Path) -> Result<Entry, ErrorReply> {
    let found = fs::symlink_metadata(path)?;
    let name = path.file_name().unwrap_or_default().to_str().unwrap();
    let modified = found
        .modified()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |time| time.as_secs_f64());
    let mut entry = if found.is_dir() {
        Entry::folder(name)
    } else if found.is_symlink() {
        let mut link = Entry::link(name, fs::read_link(path)?.to_str().unwrap());
        match fs::metadata(path) {
            Ok(target) => link.folder = target.is_dir(),
            Err(_) => link.broken = true,
        }
        link
    } else {
        Entry::file(name, found.len())
    };
    entry.modified = Some(modified);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        entry.mode = Some(found.permissions().mode() & 0o7777);
    }
    Ok(entry)
}

fn says(code: ErrorCode) -> ErrorReply {
    ErrorReply::new(code, "The plugin says why.")
}

/// Goes on until lcmd cancels.
fn until_cancelled(target: &Target<'_>) -> Result<(), ErrorReply> {
    loop {
        target.request.progress(lcmd_plugin::Progress::default())?;
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Places {
    /// What every request does first.
    fn begin(&self, target: &Target<'_>, method: &str) -> Result<(), ErrorReply> {
        let interactive = method == "connect";
        let mut password = String::new();
        let logins = target.text("logins");
        let keyed = logins
            .split(';')
            .filter_map(|login| login.split_once('='))
            .map(|(key, login)| (Some(key), login));
        for (key, login) in std::iter::once((None, target.text("login"))).chain(keyed) {
            let id = (target.connection().to_owned(), key.map(str::to_owned));
            let known = self.logged_in.lock().unwrap().contains(&id);
            if login.is_empty() || known {
                continue;
            }
            let mut wrong = false;
            loop {
                password = target.request.password_for(key, Some("Log in"), wrong)?;
                if password == login {
                    break;
                }
                if wrong && !interactive {
                    return Err(ErrorReply::new(ErrorCode::WrongPassword, "refused"));
                }
                wrong = true;
            }
            self.logged_in.lock().unwrap().insert(id);
        }
        let certificate = target.text("certificate");
        if !certificate.is_empty() {
            let choice = |id: &str, remember| AskChoice {
                id: id.to_owned(),
                label: format!("Trust {id}"),
                remember,
            };
            let answer = target.request.choose(
                &format!("certificate {certificate}"),
                "Unknown\u{1b}[1m certificate",
                "Line 1\nLine 2",
                &[choice("once", false), choice("always", true)],
            )?;
            eprintln!("trusted {answer}");
        }
        match fault(target, method) {
            "crash" => crash(),
            "hang" => sleep_for_ever(),
            "fail" => Err(ErrorReply::new(ErrorCode::Io, "it is broken")),
            "denied" => Err(says(ErrorCode::PermissionDenied)),
            "exists" => Err(says(ErrorCode::AlreadyExists)),
            "missing" => Err(says(ErrorCode::NotFound)),
            "unsupported" => Err(says(ErrorCode::Unsupported)),
            "lost" => Err(ErrorReply::new(
                ErrorCode::Unavailable,
                "the server is gone",
            )),
            "leak" => {
                eprintln!("LOGIN {password}");
                Err(ErrorReply::new(
                    ErrorCode::Io,
                    format!("LOGIN {password} failed"),
                ))
            }
            _ => Ok(()),
        }
    }
}

impl FileSystems for Places {
    fn connect(&self, target: &Target<'_>) -> Result<(), ErrorReply> {
        self.begin(target, "connect")
    }

    fn list(&self, target: &Target<'_>, entries: &mut EntrySender<'_>) -> Result<(), ErrorReply> {
        self.begin(target, "list")?;
        match fault(target, "list") {
            "endless" => {
                for number in 0_u64.. {
                    entries.add(&Entry::file(&format!("file {number}"), number))?;
                }
            }
            "empty" => loop {
                target.request.partial(json!({ "entries": [] }))?;
            },
            _ => {}
        }
        let folder = here(target);
        if let Ok(text) = fs::read_to_string(folder.join(".entries.json")) {
            let content: Value = serde_json::from_str(&text).unwrap();
            for listed in content["entries"].as_array().unwrap() {
                entries.add(&from_value(listed.clone()).unwrap())?;
            }
            if content["limit"] == true {
                entries.limit(&[Ability::Remove]);
            }
            return Ok(());
        }
        for found in fs::read_dir(folder)? {
            entries.add(&entry(&found?.path())?)?;
        }
        if fault(target, "list") == "middle" {
            entries.flush()?;
            crash();
        }
        Ok(())
    }

    fn stat(&self, target: &Target<'_>) -> Result<Entry, ErrorReply> {
        self.begin(target, "stat")?;
        let mut found = entry(&here(target))?;
        match fault(target, "stat") {
            "estimated" => {
                found.size = Some(1);
                found.estimated = true;
            }
            "unknown" => found.size = None,
            _ => {}
        }
        Ok(found)
    }

    fn read(&self, target: &Target<'_>, output: &mut Output<'_>) -> Result<(), ErrorReply> {
        self.begin(target, "read")?;
        let mut file = File::open(here(target))?;
        file.seek(SeekFrom::Start(output.offset))?;
        match fault(target, "read") {
            "short" => output.length = Some(3),
            "middle" => {
                output.length = Some(3);
                output.send_all(file)?;
                // So that the data is on its way before the process ends.
                target.request.progress(lcmd_plugin::Progress::default())?;
                crash();
            }
            "stop" => {
                output.length = Some(3);
                output.send_all(file)?;
                sleep_for_ever();
            }
            _ => {}
        }
        output.send_all(file)?;
        if fault(target, "read") == "long" {
            output.send(b"more")?;
        }
        if fault(target, "read") == "lie" {
            // Past the counting of the helper.
            target.request.send(b"x")?;
        }
        Ok(())
    }

    fn write(&self, target: &Target<'_>, input: &mut Input<'_>) -> Result<(), ErrorReply> {
        self.begin(target, "write")?;
        let path = here(target);
        match fault(target, "write") {
            "middle" => {
                let mut start = [0; 3];
                input.read_exact(&mut start)?;
                crash();
            }
            // Does not wait for the rest.
            "short" => {
                let mut start = [0; 3];
                input.read_exact(&mut start)?;
                return Ok(());
            }
            // Leaves the start of the file behind.
            "partial" => {
                let mut start = [0; 3];
                input.read_exact(&mut start)?;
                fs::write(path, start)?;
                return until_cancelled(target);
            }
            // Stores all of it, and says so when lcmd no longer waits.
            "stored" => {
                let mut contents = Vec::new();
                input.read_to_end(&mut contents)?;
                fs::write(path, contents)?;
                while !target.request.is_cancelled() {
                    target.request.progress(lcmd_plugin::Progress::default())?;
                    std::thread::sleep(Duration::from_millis(10));
                }
                return Ok(());
            }
            _ => {}
        }
        // Complete before the old file goes: `atomic_write`.
        let mut contents = Vec::new();
        input.read_to_end(&mut contents)?;
        if input.size.is_some_and(|size| size != contents.len() as u64) {
            return Err(ErrorReply::new(ErrorCode::InvalidParams, "a wrong size"));
        }
        let mut options = File::options();
        options.write(true).create(true);
        if input.new {
            options.create_new(true);
        }
        let mut file = options.open(path).map_err(exists)?;
        let offset = input.offset.unwrap_or(0);
        file.set_len(offset)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&contents)?;
        Ok(())
    }

    fn create_folder(&self, target: &Target<'_>) -> Result<(), ErrorReply> {
        self.begin(target, "create_folder")?;
        fs::create_dir(here(target)).map_err(exists)
    }

    fn remove(&self, target: &Target<'_>, folder: bool) -> Result<(), ErrorReply> {
        self.begin(target, "remove")?;
        if folder {
            fs::remove_dir(here(target))?;
        } else {
            fs::remove_file(here(target))?;
        }
        Ok(())
    }

    fn rename(&self, target: &Target<'_>, to: &str) -> Result<(), ErrorReply> {
        self.begin(target, "rename")?;
        fs::rename(here(target), path(target, to))?;
        Ok(())
    }

    fn copy(&self, target: &Target<'_>, to: &str) -> Result<(), ErrorReply> {
        self.begin(target, "copy")?;
        fs::copy(here(target), path(target, to))?;
        Ok(())
    }

    fn set(
        &self,
        target: &Target<'_>,
        modified: Option<f64>,
        mode: Option<u32>,
    ) -> Result<(), ErrorReply> {
        self.begin(target, "set")?;
        let file = File::options().write(true).open(here(target))?;
        if let Some(modified) = modified {
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs_f64(modified))?;
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        Ok(())
    }

    fn space(&self, target: &Target<'_>) -> Result<Space, ErrorReply> {
        self.begin(target, "space")?;
        Ok(Space {
            available: 1000,
            total: Some(5000),
        })
    }
}

fn exists(error: std::io::Error) -> ErrorReply {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        ErrorReply::new(ErrorCode::AlreadyExists, "it exists")
    } else {
        error.into()
    }
}
