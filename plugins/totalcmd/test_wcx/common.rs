//! What the packer plugins of the tests do. An archive is a JSON file:
//!
//! ```json
//! {"box": 1, "log": "file for a line for each call", "password": "needed for \"encrypted\"",
//!  "members": [{"name": "a.txt", "text": "contents", "do": "what goes wrong"}]}
//! ```
//!
//! Packing changes the file in place; the names of the files say what goes wrong
//! (`do-crash.txt`).
//!
//! Everything the adapter must get right about threads and order is checked here, and
//! ends the process when it is wrong.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, ThreadId};
use std::time::Duration;

use serde_json::Value;

pub const E_END_ARCHIVE: i32 = 10;
const E_BAD_DATA: i32 = 12;
const E_UNKNOWN_FORMAT: i32 = 14;
const E_ECREATE: i32 = 16;
const E_EABORTED: i32 = 21;

/// The callbacks of the adapter, whatever their characters.
#[derive(Default)]
pub struct Callbacks {
    /// Whether to go on.
    pub progress: Option<fn(size: i32) -> bool>,
    pub volume: Option<fn(mode: i32) -> bool>,
    /// The result, and the password when it is 0.
    pub password: Option<fn(mode: i32) -> (i32, String)>,
}

pub static CALLBACKS: Mutex<Callbacks> = Mutex::new(Callbacks {
    progress: None,
    volume: None,
    password: None,
});

static SETTINGS: Mutex<Option<String>> = Mutex::new(None);

pub struct Archive {
    content: Value,
    next: usize,
}

/// Aborts unless every call comes from one thread, and one after the other.
struct Alone;

static BUSY: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicBool = AtomicBool::new(false);

fn alone() -> Alone {
    static THREAD: OnceLock<ThreadId> = OnceLock::new();
    let own = thread::current().id();
    if *THREAD.get_or_init(|| own) != own || BUSY.swap(true, Ordering::SeqCst) {
        eprintln!("called from two threads");
        std::process::abort();
    }
    Alone
}

impl Drop for Alone {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

fn log(content: &Value, line: &str) {
    if let Some(path) = content["log"].as_str() {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }
}

fn read(path: &str) -> Option<Value> {
    let content: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    content.get("box").is_some().then_some(content)
}

pub fn settings(ini: &str) {
    *SETTINGS.lock().unwrap() = Some(ini.to_owned());
}

pub fn can_handle(path: &str) -> bool {
    let _alone = alone();
    read(path).is_some_and(|content| content["check"] != false)
}

/// The archive or the error.
pub fn open(path: &str, mode: i32) -> Result<*mut Archive, i32> {
    let _alone = alone();
    // What a careless plugin does.
    println!("a line on standard output");
    let content = read(path).ok_or(E_UNKNOWN_FORMAT)?;
    log(&content, ["open to list", "open to extract"][mode as usize]);
    if let Some(code) = content["open"].as_i64() {
        return Err(code as i32);
    }
    if content["names"] == "encrypted" && !unlock(&content, false) {
        return Err(E_BAD_DATA);
    }
    if content["save"] == true {
        let ini = SETTINGS.lock().unwrap().clone().unwrap();
        fs::write(ini, "[test]\n").unwrap();
    }
    if OPEN.swap(true, Ordering::SeqCst) {
        eprintln!("two archives are open");
        std::process::abort();
    }
    Ok(Box::into_raw(Box::new(Archive { content, next: 0 })))
}

pub fn close(archive: &Archive) {
    let _alone = alone();
    OPEN.store(false, Ordering::SeqCst);
    log(&archive.content, "close");
}

/// The password from the adapter fits.
fn unlock(content: &Value, insist: bool) -> bool {
    let ask = CALLBACKS.lock().unwrap().password.unwrap();
    // First without a question to the user, as plugins do.
    for mode in [3, 2]
        .into_iter()
        .chain(insist.then_some([2; 1000]).into_iter().flatten())
    {
        let (result, password) = ask(mode);
        log(content, &format!("password {mode}: {result}"));
        if result != 0 {
            return false;
        }
        if content["password"] == password.as_str() {
            return true;
        }
        if !insist {
            return false;
        }
    }
    false
}

fn progress() -> bool {
    report(-5)
}

/// Bytes, or with a minus percent.
fn report(size: i32) -> bool {
    let callback = CALLBACKS.lock().unwrap().progress.unwrap();
    callback(size)
}

/// The fields of a header.
pub struct Header {
    pub name: Vec<u16>,
    pub bytes: Vec<u8>,
    pub size: u64,
    pub packed: u64,
    pub time: i32,
    pub attributes: i32,
    pub flags: i32,
}

pub fn next(archive: &mut Archive) -> Result<Header, i32> {
    let _alone = alone();
    if archive.content["endless"] == true && archive.next > 0 {
        archive.next = 1;
    }
    let members = archive.content["members"].as_array().unwrap();
    let member = members
        .get(archive.next.min(members.len()))
        .or_else(|| (archive.content["endless"] == true).then(|| &members[0]));
    let member = member.ok_or(E_END_ARCHIVE)?;
    let number = |key: &str| member[key].as_i64();
    if let Some(code) = number("header") {
        return Err(code as i32);
    }
    let name = member["name"].as_str().unwrap_or_default();
    let numbers = |key: &str| {
        let list = member[key].as_array()?;
        Some(
            list.iter()
                .map(|n| n.as_u64().unwrap() as u16)
                .collect::<Vec<_>>(),
        )
    };
    let units = numbers("units").unwrap_or_else(|| name.encode_utf16().collect());
    Ok(Header {
        bytes: numbers("bytes").map_or_else(
            || name.as_bytes().to_vec(),
            |list| list.iter().map(|byte| *byte as u8).collect(),
        ),
        name: units,
        size: number("size").map_or(contents(member).len() as u64, |size| size as u64),
        packed: number("packed").unwrap_or(0) as u64,
        time: number("time").unwrap_or(0) as i32,
        attributes: number("attributes").unwrap_or(0x20) as i32,
        flags: if member["encrypted"] == true { 4 } else { 0 },
    })
}

fn contents(member: &Value) -> Vec<u8> {
    let text = member["text"].as_str().unwrap_or_default();
    text.repeat(member["times"].as_u64().unwrap_or(1) as usize)
        .into_bytes()
}

/// Fills a name of the interface; a long one leaves no room for a NUL.
pub fn fill<C: Copy>(buffer: &mut [C], name: &[C]) {
    let count = buffer.len().min(name.len());
    buffer[..count].copy_from_slice(&name[..count]);
}

pub fn process(archive: &mut Archive, operation: i32, target: Option<String>) -> i32 {
    let _alone = alone();
    let content = &archive.content;
    let members = content["members"].as_array().unwrap();
    let member = &members[archive.next.min(members.len() - 1)];
    archive.next += 1;
    let Some(target) = target.filter(|_| operation == 2) else {
        assert_eq!(operation, 0);
        return 0;
    };
    let name = member["name"].as_str().unwrap_or("?");
    log(content, &format!("extract {name}"));
    match member["do"].as_str() {
        None => {}
        Some("crash") => std::process::abort(),
        Some("panic") => panic!("a bug of the plugin"),
        Some("hang") => loop {
            thread::sleep(Duration::from_secs(1));
        },
        Some("wait") => {
            while progress() {
                thread::sleep(Duration::from_millis(5));
            }
            log(content, "stopped");
            return E_EABORTED;
        }
        Some("work") => {
            // Longer than lcmd accepts silence in the test.
            for _ in 0..30 {
                thread::sleep(Duration::from_millis(100));
                if !progress() {
                    return E_EABORTED;
                }
            }
        }
        Some("grow") => {
            let mut file = fs::File::create(&target).unwrap();
            while progress() {
                file.write_all(&[7; 4096]).unwrap();
                thread::sleep(Duration::from_millis(1));
            }
            return E_EABORTED;
        }
        Some("fail") => {
            fs::write(&target, "a part").unwrap();
            return member["code"].as_i64().unwrap() as i32;
        }
        Some("nothing") => return 0,
        // Looks for the file by the name of the target, and does not tell when there is
        // none, as a real plugin does.
        Some("by name") => {
            let file = |path: &str| path.rsplit(['/', '\\']).next().unwrap().to_owned();
            if file(&target) != file(name) {
                return 0;
            }
        }
        Some("folder") => {
            fs::create_dir(&target).unwrap();
            fs::write(format!("{target}/x"), "x").unwrap();
            return 0;
        }
        Some("volume") => {
            let volume = CALLBACKS.lock().unwrap().volume.unwrap();
            assert!(volume(1));
            return if volume(0) { 0 } else { E_EABORTED };
        }
        Some("ask") => {
            if !unlock(content, false) {
                return E_BAD_DATA;
            }
        }
        // Only through Wine, where it must not appear: Windows would wait for the user.
        #[cfg(windows)]
        Some("dialog") => {
            #[link(name = "user32")]
            unsafe extern "system" {
                fn MessageBoxW(
                    owner: *const u8,
                    text: *const u16,
                    title: *const u16,
                    kind: u32,
                ) -> i32;
            }
            let text = [u16::from(b'x'), 0];
            // SAFETY: the texts end with a NUL.
            let button = unsafe { MessageBoxW(std::ptr::null(), text.as_ptr(), text.as_ptr(), 0) };
            log(content, &format!("button {button}"));
        }
        #[cfg(unix)]
        Some("link") => {
            let to = member["to"].as_str().unwrap();
            std::os::unix::fs::symlink(to, &target).unwrap();
            return 0;
        }
        Some(other) => panic!("{other}"),
    }
    if member["encrypted"] == true && !unlock(content, content["insist"] == true) {
        return E_BAD_DATA;
    }
    assert!(!fs::exists(&target).unwrap(), "the target exists");
    fs::write(&target, contents(member)).map_or(E_ECREATE, |()| 0)
}

const PACK_SAVE_PATHS: i32 = 2;
const PACK_ENCRYPT: i32 = 4;

fn write(path: &str, content: &Value) {
    fs::write(path, content.to_string()).unwrap();
}

/// The number at the end of the name, as in `do-fail-19`.
fn number(name: &str) -> i32 {
    name.rsplit('-').next().unwrap().parse().unwrap()
}

/// What goes wrong with a file of this name; the result ends the packing.
fn fault(name: &str) -> Option<i32> {
    if name.contains("do-crash") {
        std::process::abort();
    }
    if name.contains("do-hang") {
        loop {
            thread::sleep(Duration::from_secs(1));
        }
    }
    if name.contains("do-wait") {
        while progress() {
            thread::sleep(Duration::from_millis(5));
        }
        return Some(E_EABORTED);
    }
    name.contains("do-fail").then(|| number(name))
}

/// `PackFiles`.
pub fn pack(
    path: &str,
    folder: Option<&str>,
    source: &str,
    names: &[String],
    flags: i32,
    is_single: bool,
) -> i32 {
    let _alone = alone();
    assert_eq!(flags & !PACK_ENCRYPT, PACK_SAVE_PATHS);
    assert!(source.ends_with(std::path::is_separator), "{source}");
    assert!(!OPEN.load(Ordering::SeqCst), "an archive is open");
    let mut content = if fs::exists(path).unwrap() {
        read(path).unwrap()
    } else {
        serde_json::json!({ "box": 1, "members": [] })
    };
    log(
        &content,
        &format!("pack {} to {}", names.len(), folder.unwrap_or("-")),
    );
    let encrypts = flags & PACK_ENCRYPT != 0;
    if encrypts && !names.iter().any(|name| name.contains("do-plain")) {
        let ask = CALLBACKS.lock().unwrap().password.unwrap();
        let (result, password) = ask(2);
        if result != 0
            || content["password"]
                .as_str()
                .is_some_and(|own| own != password)
        {
            return E_BAD_DATA;
        }
        content["password"] = password.into();
    }
    for name in names {
        if let Some(result) = fault(name) {
            // Half of it is there.
            fs::write(path, "{").unwrap();
            return result;
        }
        let separator = std::path::MAIN_SEPARATOR;
        let full = folder.map_or(name.clone(), |folder| format!("{folder}{separator}{name}"));
        let file = format!("{source}{name}");
        let found = fs::metadata(&file).unwrap();
        let time = found.modified().unwrap();
        let time = time
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        if let Some(full) = full.strip_suffix(std::path::is_separator) {
            assert!(found.is_dir(), "{file}");
            let member = serde_json::json!({ "name": full, "attributes": 0x10, "time": time });
            content["members"].as_array_mut().unwrap().push(member);
            continue;
        }
        assert!(found.is_file(), "{file}");
        let mut text = fs::read_to_string(&file).unwrap();
        assert!(report(text.len() as i32));
        if name.contains("do-short") {
            text.pop();
        }
        let full = if is_single {
            // As plugins for single compressed files do.
            let own = std::path::Path::new(path).file_stem().unwrap();
            own.to_str().unwrap().to_owned()
        } else {
            full
        };
        let members = content["members"].as_array_mut().unwrap();
        if name.contains("do-lose") {
            members.clear();
        }
        if !name.contains("do-keep") {
            members.retain(|member| !is_same(&member["name"], &full));
        }
        if !name.contains("do-forget") {
            members.push(serde_json::json!({
                "name": full, "text": text, "time": time, "encrypted": encrypts,
            }));
        }
    }
    if names.iter().any(|name| name.contains("do-nothing")) {
        // There was none before a new one.
        let _ = fs::remove_file(path);
        return 0;
    }
    write(path, &content);
    0
}

/// Whether both name the same member, with any separators.
fn is_same(stored: &serde_json::Value, name: &str) -> bool {
    stored.as_str().unwrap().replace('\\', "/") == name.replace('\\', "/")
}

/// `DeleteFiles`.
pub fn delete(path: &str, names: &[String]) -> i32 {
    let _alone = alone();
    assert!(!OPEN.load(Ordering::SeqCst), "an archive is open");
    let mut content = read(path).unwrap();
    log(&content, &format!("delete {}", names.join(" ")));
    let members = content["members"].as_array_mut().unwrap();
    for name in names {
        if let Some(result) = fault(name) {
            return result;
        }
        let before = members.len();
        if let Some(folder) = name.strip_suffix("*.*") {
            let folder = folder.strip_suffix(std::path::is_separator).unwrap();
            members.retain(|member| {
                let rest = member["name"].as_str().unwrap().strip_prefix(folder);
                !rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
            });
        } else {
            let place = members
                .iter()
                .position(|member| is_same(&member["name"], name));
            members.remove(place.unwrap_or_else(|| panic!("{name}")));
        }
        assert!(members.len() < before, "{name}");
    }
    if members.is_empty() && content["vanishes"] == true {
        fs::remove_file(path).unwrap();
    } else {
        write(path, &content);
    }
    0
}
