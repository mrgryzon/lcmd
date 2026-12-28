//! What the file system plugins of the tests do. Their files are in memory; at first they
//! are those of a JSON file, which is where the plugin was told to keep its settings:
//!
//! ```json
//! {"log": "file for a line for each call", "password": "of the folder \"safe\"",
//!  "put": "what goes wrong when a file is stored",
//!  "tree": {"\\docs": {"folder": true}, "\\docs\\a.txt": {"text": "contents", "do": "…"}}}
//! ```
//!
//! An entry may also have `name`, `size`, `time`, `attributes` and `mode`, which are listed as
//! they are. Everything the adapter must get right about threads and order is checked here,
//! and ends the process when it is wrong.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread::{self, ThreadId};
use std::time::Duration;

use serde_json::{Value, json};

pub const OK: i32 = 0;
const EXISTS: i32 = 1;
const NOT_FOUND: i32 = 2;
const READ_ERROR: i32 = 3;
const WRITE_ERROR: i32 = 4;
const ABORTED: i32 = 5;
const NOT_SUPPORTED: i32 = 6;
const EXISTS_RESUME: i32 = 7;

/// `FILE_ATTRIBUTE_DIRECTORY`.
const FOLDER: u64 = 0x10;
/// The values that mean that there is no time.
const NO_TIME: u64 = 0xffff_ffff_ffff_fffe;

/// The callbacks of the adapter, whatever their characters.
#[derive(Clone, Copy)]
pub struct Callbacks {
    /// Whether to stop.
    pub progress: fn(percent: i32) -> bool,
    pub log: fn(kind: i32, text: &str),
    /// The type, the title, the text and the answer it begins with.
    pub request: fn(kind: i32, title: &str, text: &str, returned: &str) -> Option<String>,
}

#[derive(Default)]
struct State {
    settings: Value,
    tree: BTreeMap<String, Value>,
    logged_in: bool,
    agreed: bool,
    /// The operation between two calls of `FsStatusInfo`.
    operation: Option<i32>,
}

static CALLBACKS: OnceLock<Callbacks> = OnceLock::new();
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// One entry of a folder that is being listed.
pub struct Listed {
    pub name: String,
    pub attributes: u32,
    pub size: u64,
    pub time: u64,
    pub mode: u32,
}

pub struct Search {
    entries: Vec<Listed>,
    next: usize,
    endless: bool,
}

/// Aborts unless every call comes from one thread, and one after the other.
struct Alone;

static BUSY: AtomicBool = AtomicBool::new(false);

fn alone() -> Alone {
    static THREAD: OnceLock<ThreadId> = OnceLock::new();
    let own = thread::current().id();
    if *THREAD.get_or_init(|| own) != own || BUSY.swap(true, Ordering::SeqCst) {
        fail("called from two threads");
    }
    Alone
}

impl Drop for Alone {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

fn fail(text: &str) -> ! {
    eprintln!("{text}");
    std::process::abort();
}

/// Not held while a callback runs: it may take long.
fn state() -> MutexGuard<'static, Option<State>> {
    STATE
        .lock()
        .unwrap_or_else(|error| fail(&error.to_string()))
}

fn with<T>(act: impl FnOnce(&mut State) -> T) -> T {
    act(state().get_or_insert_default())
}

fn log(line: &str) {
    let path = with(|state| state.settings["log"].as_str().map(str::to_owned));
    if let Some(path) = path {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(format!("{line}\n").as_bytes()).unwrap();
    }
}

fn callbacks() -> Callbacks {
    *CALLBACKS.get().unwrap_or_else(|| fail("no FsInit"))
}

/// Within a pair of calls of `FsStatusInfo` for this operation.
fn during(expected: i32) {
    let operation = with(|state| state.operation);
    if operation != Some(expected) {
        fail(&format!("operation {operation:?} instead of {expected}"));
    }
}

pub fn init(callbacks: Callbacks) {
    let _alone = alone();
    if CALLBACKS.set(callbacks).is_err() {
        fail("FsInit twice");
    }
}

pub fn set_params(size: i32, version: [u32; 2], ini: &str) {
    let _alone = alone();
    callbacks();
    if size != 272 || version != [10, 2] {
        fail("wrong parameters");
    }
    let text = fs::read_to_string(ini).unwrap_or_else(|_| "{}".into());
    let settings: Value = serde_json::from_str(&text).unwrap();
    let tree = settings["tree"].as_object().cloned().unwrap_or_default();
    with(|state| {
        state.tree = tree.into_iter().collect();
        state.settings = settings;
    });
}

pub fn status(folder: &str, start_or_end: i32, operation: i32) {
    let _alone = alone();
    let is_right = with(|state| match start_or_end {
        0 => state.operation.replace(operation).is_none(),
        _ => state.operation.take() == Some(operation),
    });
    if !is_right || !folder.starts_with('\\') {
        fail("FsStatusInfo in the wrong order");
    }
}

/// The path without the parts a folder inside itself adds.
fn real(path: &str) -> String {
    match path.find("\\loop") {
        Some(at) => format!("{}\\loop", &path[..at]),
        None => path.to_owned(),
    }
}

fn node(path: &str) -> Option<Value> {
    with(|state| state.tree.get(&real(path)).cloned())
}

fn parent(path: &str) -> &str {
    path.rsplit_once('\\').map_or("", |(parent, _)| parent)
}

fn is_folder(node: &Value) -> bool {
    node["folder"] == json!(true)
}

/// Asks what a folder needs to be opened; whether that went well.
fn open(path: &str) -> bool {
    let Callbacks { log, request, .. } = callbacks();
    let is_vault = path.starts_with("\\vault");
    if (path.starts_with("\\safe") || is_vault) && !with(|state| state.logged_in) {
        let right = with(|state| state.settings["password"].as_str().map(str::to_owned));
        let Some(given) = request(2, "Safe", "Password of the safe", "") else {
            return false;
        };
        if Some(&given) != right.as_ref() {
            log(6, &format!("{given} is refused"));
            return false;
        }
        with(|state| state.logged_in = true);
        log(3, &format!("PASS {given}"));
        log(
            1,
            if is_vault {
                "CONNECT \\vault"
            } else {
                "CONNECT \\safe"
            },
        );
    }
    if path.starts_with("\\either") {
        // Goes on after a no.
        let _ = request(9, "", "Faster?", "");
    }
    if path.starts_with("\\ask") && !with(|state| state.agreed) {
        // Not an error at all.
        log(6, "Method: slow");
        if request(9, "", "Go on?", "").is_none() {
            return false;
        }
        with(|state| state.agreed = true);
    }
    if path.starts_with("\\user") {
        return request(1, "", "Who?", "me").as_deref() == Some("me");
    }
    if path.starts_with("\\typed") {
        return request(0, "", "A number", "").is_some();
    }
    true
}

/// The entries of a folder; the error of the system when there are none.
pub fn find_first(path: &str) -> Result<(Search, Listed), i32> {
    let _alone = alone();
    during(1);
    log(&format!("list {path}"));
    if !path.starts_with('\\') || path.len() > 1 && path.ends_with('\\') {
        fail("a wrong path");
    }
    // It leaves another error than that of a folder that may not be opened.
    if path.starts_with("\\vault") && !open(path) {
        return Err(super::NOT_FOUND);
    }
    let folder = node(path).unwrap_or_else(|| json!({ "folder": path == "\\" }));
    if !is_folder(&folder) {
        return Err(super::NOT_FOUND);
    }
    if folder["do"] == "crash" {
        fail("crash");
    }
    if folder["do"] == "refuse" {
        (callbacks().log)(6, "Not\ntoday");
        return Err(super::DENIED);
    }
    if !open(path) {
        return Err(super::DENIED);
    }
    let inside = if path == "\\" {
        String::new()
    } else {
        real(path)
    };
    let mut entries: Vec<Listed> = with(|state| {
        let nodes = state.tree.iter();
        let nodes = nodes.filter(|(path, _)| **path != "\\" && parent(path) == inside);
        nodes.map(|(path, node)| listed(path, node)).collect()
    });
    if inside.ends_with("\\loop") {
        entries.push(listed("\\loop", &folder));
    }
    let first = entries.first().map(copy).ok_or(super::NO_MORE_FILES)?;
    let search = Search {
        entries,
        next: 1,
        endless: folder["do"] == "endless",
    };
    Ok((search, first))
}

fn listed(path: &str, node: &Value) -> Listed {
    let name = path.rsplit('\\').next().unwrap();
    let is_folder = is_folder(node);
    let number = |key: &str, otherwise: u64| node[key].as_u64().unwrap_or(otherwise);
    let small = |number: u64| u32::try_from(number).unwrap();
    Listed {
        name: node["name"].as_str().unwrap_or(name).to_owned(),
        attributes: small(number("attributes", if is_folder { FOLDER } else { 0x20 })),
        size: number("size", text(node).len() as u64),
        time: number("time", NO_TIME),
        mode: small(number("mode", 0)),
    }
}

fn copy(listed: &Listed) -> Listed {
    Listed {
        name: listed.name.clone(),
        ..*listed
    }
}

fn text(node: &Value) -> &str {
    node["text"].as_str().unwrap_or_default()
}

pub fn find_next(search: &mut Search) -> Option<Listed> {
    let _alone = alone();
    during(1);
    search.next += 1;
    if search.endless {
        return Some(Listed {
            name: format!("{}", search.next),
            ..copy(&search.entries[0])
        });
    }
    search.entries.get(search.next - 1).map(copy)
}

pub fn find_close(_: Search) {
    let _alone = alone();
    during(1);
    log("close");
}

/// Goes on until the adapter wants it to stop.
fn until_stopped() {
    log("waiting");
    while !(callbacks().progress)(50) {
        thread::sleep(Duration::from_millis(5));
    }
    log("stopped");
}

pub fn get(remote: &str, local: &str, flags: i32, info: [u32; 5]) -> i32 {
    let _alone = alone();
    during(2);
    log(&format!("get {remote}"));
    let Some(node) = node(remote) else {
        return NOT_FOUND;
    };
    let listed = listed(remote, &node);
    let size = u64::from(info[1]) << 32 | u64::from(info[0]);
    if flags != 0 || size != listed.size || info[4] != listed.attributes {
        fail("the wrong information about a file");
    }
    if fs::symlink_metadata(local).is_ok() {
        return EXISTS;
    }
    let text = text(&node);
    match node["do"].as_str().unwrap_or_default() {
        "crash" => fail("crash"),
        "hang" => loop {
            thread::sleep(Duration::from_secs(1));
        },
        "slow" => {
            until_stopped();
            return ABORTED;
        }
        "error" => return READ_ERROR,
        "odd error" => return -77,
        "abort" => return ABORTED,
        "not supported" => return NOT_SUPPORTED,
        "nothing" => return OK,
        "folder" => fs::create_dir(local).unwrap(),
        "other name" => fs::write(format!("{local}.converted"), text).unwrap(),
        "long" => fs::write(local, format!("{text} and more")).unwrap(),
        "short" => fs::write(local, "").unwrap(),
        "endless" => {
            let mut file = fs::File::create(local).unwrap();
            while !(callbacks().progress)(1) {
                file.write_all(&[0; 4096]).unwrap();
            }
            return ABORTED;
        }
        _ => fs::write(local, text).unwrap(),
    }
    // As many plugins do, whatever it means.
    let _ = (callbacks().progress)(100);
    OK
}

pub fn put(local: &str, remote: &str, flags: i32) -> i32 {
    let _alone = alone();
    during(4);
    log(&format!("put {remote} {flags}"));
    let exists = node(remote).is_some();
    if exists && flags & 1 == 0 {
        // Both are allowed.
        return if remote.len().is_multiple_of(2) {
            EXISTS
        } else {
            EXISTS_RESUME
        };
    }
    if !parent(remote).is_empty() && node(parent(remote)).is_none() {
        return WRITE_ERROR;
    }
    let fault = with(|state| state.settings["put"].as_str().map(str::to_owned));
    let store = |text: &str| {
        let node = json!({ "text": text });
        with(|state| state.tree.insert(remote.to_owned(), node));
    };
    match fault.as_deref() {
        Some("full") => {
            store("a part");
            (callbacks().log)(6, "No room left");
            return WRITE_ERROR;
        }
        Some("slow") => {
            store("a part");
            until_stopped();
            return ABORTED;
        }
        _ => {}
    }
    let Ok(text) = fs::read_to_string(local) else {
        return NOT_FOUND;
    };
    store(&text);
    OK
}

pub fn delete(path: &str) -> bool {
    let _alone = alone();
    during(8);
    log(&format!("delete {path}"));
    let Some(node) = node(path).filter(|node| !is_folder(node) || node["attributes"].is_u64())
    else {
        return false;
    };
    if node["do"] == "confirm" && (callbacks().request)(10, "Delete", "Really?", "").is_none() {
        return false;
    }
    if node["do"] == "keep" {
        (callbacks().request)(8, "Error", "It is needed", "");
        return false;
    }
    with(|state| state.tree.remove(path)).is_some()
}

pub fn remove_folder(path: &str) -> bool {
    let _alone = alone();
    during(8);
    log(&format!("rmdir {path}"));
    let is_empty = with(|state| state.tree.keys().all(|other| parent(other) != path));
    let is_folder = node(path).is_some_and(|node| is_folder(&node));
    is_empty && is_folder && with(|state| state.tree.remove(path)).is_some()
}

pub fn create_folder(path: &str) -> bool {
    let _alone = alone();
    during(10);
    log(&format!("mkdir {path}"));
    if node(path).is_some() || path.ends_with("impossible") {
        return false;
    }
    let node = json!({ "folder": true });
    with(|state| state.tree.insert(path.to_owned(), node));
    true
}

pub fn rename(from: &str, to: &str, is_move: bool, overwrite: bool, info: [u32; 5]) -> i32 {
    let _alone = alone();
    during(6);
    log(&format!(
        "{} {from} {to}",
        if is_move { "move" } else { "copy" }
    ));
    let Some(node) = node(from) else {
        return NOT_FOUND;
    };
    if (info[0] == 0 && info[1] == u32::MAX) != is_folder(&node) {
        fail("a folder must be told apart from a file");
    }
    if node["do"] == "do not copy" && !is_move {
        return NOT_SUPPORTED;
    }
    if !overwrite && self::node(to).is_some() {
        return EXISTS;
    }
    with(|state| {
        let inside = format!("{from}\\");
        let paths: Vec<String> = state.tree.keys().cloned().collect();
        for path in paths {
            if path != from && !path.starts_with(&inside) {
                continue;
            }
            let node = state.tree[&path].clone();
            if is_move {
                state.tree.remove(&path);
            }
            state
                .tree
                .insert(format!("{to}{}", &path[from.len()..]), node);
        }
    });
    OK
}

/// Three times; 0 for none was given.
pub fn set_time(path: &str, times: [Option<u64>; 3]) -> bool {
    let _alone = alone();
    during(9);
    log(&format!("time {path}"));
    let [None, None, Some(time)] = times else {
        fail("only the time of the change was wanted");
    };
    with(|state| {
        let node = state.tree.get_mut(path);
        node.map(|node| node["time"] = json!(time)).is_some()
    })
}

pub fn disconnect(root: &str) -> bool {
    let _alone = alone();
    if with(|state| state.operation).is_some() {
        fail("disconnected during an operation");
    }
    log(&format!("disconnect {root}"));
    true
}
