//! The metadata providers of the test plugin (`tests/support/provides.toml`).
//! What happens depends on the start of the file's name.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lcmd_plugin::metadata::{Metadata, Subject, Values};
use lcmd_plugin::{ErrorCode, ErrorReply, Progress, json};

pub struct Facts;

static RUNNING: AtomicUsize = AtomicUsize::new(0);

impl Metadata for Facts {
    fn read(&self, file: &Subject<'_>, fields: &[String]) -> Result<Values, ErrorReply> {
        let name = file.source.name.as_str();
        if name.starts_with("crash") {
            std::process::exit(3);
        }
        if name.starts_with("hang") {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        // Until cancelled; says that it is at work.
        if name.starts_with("wait") {
            loop {
                file.request.check_cancelled()?;
                file.request.progress(Progress::default())?;
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if name.starts_with("fail") {
            return Err(ErrorReply::new(ErrorCode::InvalidData, "not\u{7} a fact"));
        }
        let mut values = Values::new();
        if file.provider != "facts" {
            // How many requests are at work at the same time.
            let running = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::sleep(Duration::from_millis(100));
            values.insert("running".into(), json!(running));
            RUNNING.fetch_sub(1, Ordering::SeqCst);
            return Ok(values);
        }
        // Read through lcmd, not by the path.
        let mut start = [0; 64];
        let count = if file.folder {
            0
        } else {
            file.request.read(file.source.id, 0, &mut start)?
        };
        let line = String::from_utf8_lossy(&start[..count]);
        for field in fields {
            let value = match field.as_str() {
                "text" => json!(line.lines().next().unwrap_or("folder")),
                "number" => json!(file.source.size.unwrap_or(0)),
                "size" => json!(2048),
                "date" => json!(86_400.5),
                "duration" => json!(75),
                "flag" => json!(true),
                "wrong" => json!(5),
                "negative" => json!(-1),
                "far" => json!(1e300),
                "long" => json!(format!("a\u{7}\u{202e}{}", "x".repeat(5000))),
                _ => continue,
            };
            values.insert(field.clone(), value);
        }
        values.insert("unknown".into(), json!("never asked for"));
        Ok(values)
    }
}
