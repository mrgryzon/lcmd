//! What the content plugins of the tests do. The values come from the file, which is JSON:
//!
//! ```json
//! {"log": "file for a line for each call", "Count": 5, "fault": "what goes wrong"}
//! ```
//!
//! As in `test_wcx/`, calls that are not one after the other end the process.

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, ThreadId};
use std::time::Duration;

use serde_json::Value;

const FIELD_EMPTY: i32 = -3;
const FULL_TEXT: i32 = 9;
pub const STRING_WIDE: i32 = 11;

/// Name, units and type.
type Field = (&'static str, &'static str, i32);

pub const FIELDS: &[Field] = &[
    ("Count", "", 1),
    ("Big", "kbytes|bytes", 2),
    ("Gain", "dB", 3),
    ("Length", "s|min", 1),
    ("Day", "", 4),
    ("Hour", "", 5),
    ("Taken", "", 10),
    ("Flag", "", 6),
    ("Kind", "one|two", 7),
    ("Title", "", 8),
    ("Wide", "", STRING_WIDE),
    ("Search", "", 8),
    ("Fault", "", 8),
    ("All text", "", FULL_TEXT),
];

/// The place of the field that needs a parameter.
pub const SEARCH: i32 = 11;

static BUSY: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);
static STOPS: AtomicUsize = AtomicUsize::new(0);
static SETTINGS: Mutex<Option<String>> = Mutex::new(None);

/// Aborts unless every call comes from one thread, and one after the other.
struct Alone;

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

pub fn settings(ini: String) {
    *SETTINGS.lock().unwrap() = Some(ini);
}

/// What the settings say goes wrong when the plugin tells about itself.
fn wish() -> String {
    let ini = SETTINGS.lock().unwrap().clone();
    ini.and_then(|ini| fs::read_to_string(ini).ok())
        .unwrap_or_default()
}

/// # Safety
///
/// `target` has room for `room` elements.
unsafe fn put<C: Copy + Default>(target: *mut C, room: usize, text: &[C]) {
    let count = text.len().min(room - 1);
    // SAFETY: with the NUL it is not more than `room`.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), target, count);
        *target.add(count) = C::default();
    }
}

/// # Safety
///
/// `name` and `units` have room for `room` bytes.
pub unsafe fn field(all: &[Field], index: i32, name: *mut u8, units: *mut u8, room: i32) -> i32 {
    let _alone = alone();
    // What a careless plugin does.
    println!("a line on standard output");
    let room = usize::try_from(room).unwrap();
    let wish = wish();
    let place = usize::try_from(index).unwrap();
    let field = match wish.as_str() {
        "crash" => std::process::abort(),
        "hang" => loop {
            thread::sleep(Duration::from_secs(1));
        },
        "none" => None,
        // Without an end, and all alike.
        "many" => Some(("Same", "a|b|c", 1)),
        "full" if index == 0 => {
            // No NUL, and more than there is room for.
            for buffer in [name, units] {
                // SAFETY: the adapter has some room to spare for that.
                unsafe { std::ptr::write_bytes(buffer, b'x', room + 2) };
            }
            return 1;
        }
        _ => all.get(place).copied(),
    };
    let Some((own, own_units, kind)) = field else {
        return 0;
    };
    // SAFETY: up to the caller.
    unsafe {
        put(name, room, own.as_bytes());
        put(units, room, own_units.as_bytes());
    }
    kind
}

/// # Safety
///
/// `text` has room for `room` bytes.
pub unsafe fn detect(text: *mut u8, room: i32) {
    let _alone = alone();
    let detect = match wish().as_str() {
        "nonsense" => "EXT=\"TCD\" | (((",
        _ => "EXT=\"TCD\" | (EXT=\"TXT\" & [0]=\"{\" & SIZE<100000)",
    };
    // SAFETY: up to the caller.
    unsafe { put(text, usize::try_from(room).unwrap(), detect.as_bytes()) };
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

pub fn stop(path: &str) {
    if !BUSY.load(Ordering::SeqCst) {
        eprintln!("stopped although nothing runs");
        std::process::abort();
    }
    assert_ne!(path, "");
    STOPS.fetch_add(1, Ordering::SeqCst);
    STOPPED.store(true, Ordering::SeqCst);
}

pub fn unloading() {
    let _alone = alone();
    if let Some(ini) = SETTINGS.lock().unwrap().clone() {
        fs::write(format!("{ini}.unloaded"), "").unwrap();
    }
}

/// `ContentGetValue`. `is_wide`: the text after a number is in wide characters.
///
/// # Safety
///
/// `target` has room for `room` bytes.
pub unsafe fn value(
    all: &[Field],
    path: &str,
    index: i32,
    unit: i32,
    target: *mut c_void,
    room: i32,
    is_wide: bool,
) -> i32 {
    let _alone = alone();
    STOPPED.store(false, Ordering::SeqCst);
    let room = usize::try_from(room).unwrap();
    let (name, _, kind) = all[usize::try_from(index).unwrap()];
    if fs::metadata(path).is_ok_and(|found| found.is_dir()) {
        if name != "Title" {
            return FIELD_EMPTY;
        }
        // SAFETY: up to the caller.
        unsafe { put(target.cast::<u8>(), room, b"a folder") };
        return 8;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return -2;
    };
    let Ok(content) = serde_json::from_str::<Value>(&text) else {
        return FIELD_EMPTY;
    };
    log(&content, &format!("{name} {unit}"));
    if name == "Fault" {
        // SAFETY: up to the caller.
        return unsafe { fault(&content, target, room) };
    }
    let value = &content[name];
    if value.is_null() {
        return FIELD_EMPTY;
    }
    let integer = |value: &Value| value.as_i64().unwrap();
    // SAFETY: up to the caller; no value is longer than the room.
    unsafe {
        match kind {
            1 => {
                let divisor = if unit == 1 { 60 } else { 1 };
                let number = i32::try_from(integer(value)).unwrap() / divisor;
                target.cast::<i32>().write_unaligned(number);
            }
            2 => {
                assert_eq!(unit, 1);
                target.cast::<i64>().write_unaligned(integer(value));
            }
            3 => {
                target
                    .cast::<f64>()
                    .write_unaligned(value[0].as_f64().unwrap_or(f64::NAN));
                let shown = value[1].as_str().unwrap_or_default();
                let after = target.cast::<u8>().add(8);
                if is_wide {
                    let shown: Vec<u16> = shown.encode_utf16().collect();
                    put(target.cast::<u16>().add(4), (room - 8) / 2, &shown);
                } else {
                    put(after, room - 8, shown.as_bytes());
                }
            }
            4 | 5 => {
                for at in 0..3 {
                    let number = u16::try_from(integer(&value[at])).unwrap();
                    target.cast::<u16>().add(at).write_unaligned(number);
                }
            }
            6 => target
                .cast::<i32>()
                .write_unaligned(i32::from(value == true) * 256),
            10 => target
                .cast::<u64>()
                .write_unaligned(value.as_u64().unwrap()),
            // Newer plugins return wide text for a field with narrow text.
            STRING_WIDE | 8 if is_wide => {
                let text: Vec<u16> = value.as_str().unwrap().encode_utf16().collect();
                put(target.cast::<u16>(), room / 2, &text);
                return STRING_WIDE;
            }
            _ => put(
                target.cast::<u8>(),
                room,
                value.as_str().unwrap().as_bytes(),
            ),
        }
    }
    kind
}

/// # Safety
///
/// `target` has room for `room` bytes, and some to spare.
unsafe fn fault(content: &Value, target: *mut c_void, room: usize) -> i32 {
    match content["fault"].as_str() {
        None => content["result"].as_i64().map_or(FIELD_EMPTY, |result| {
            // SAFETY: up to the caller.
            unsafe { put(target.cast::<u8>(), room, b"not a value") };
            i32::try_from(result).unwrap()
        }),
        Some("crash") => std::process::abort(),
        Some("panic") => panic!("a bug of the plugin"),
        Some("hang") => loop {
            thread::sleep(Duration::from_secs(1));
        },
        Some("wait") => {
            log(content, "waits");
            while !STOPPED.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            // Until the adapter has done it again, which it does for as long as this runs.
            let stops = STOPS.load(Ordering::SeqCst);
            while STOPS.load(Ordering::SeqCst) == stops {
                thread::sleep(Duration::from_millis(5));
            }
            log(content, "stopped");
            FIELD_EMPTY
        }
        Some("full") => {
            // No NUL, and a little more than there is room for.
            // SAFETY: up to the caller.
            unsafe { std::ptr::write_bytes(target.cast::<u8>(), b'x', room + 2) };
            8
        }
        Some(other) => panic!("{other}"),
    }
}

/// The text at `pointer` up to its NUL.
///
/// # Safety
///
/// There is one.
pub unsafe fn units<C: Copy + Default + PartialEq>(pointer: *const C) -> Vec<C> {
    let mut all = Vec::new();
    // SAFETY: up to the caller.
    unsafe {
        while *pointer.add(all.len()) != C::default() {
            all.push(*pointer.add(all.len()));
        }
    }
    all
}
