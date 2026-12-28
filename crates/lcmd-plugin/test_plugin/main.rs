//! The plugin the tests of the host start: it can do everything right and most
//! things wrong. The arguments of its manifest change the handshake, the methods
//! do the rest. [`archives`] has its archive types, [`places`] its file systems.

mod archives;
mod fields;
mod places;
mod viewers;

use std::io::{Read as _, Write as _};
use std::process::{Command, Stdio};
use std::time::Duration;

use lcmd_plugin::{
    ErrorCode, ErrorReply, Info, Plugin, Progress, Request, Value, from_value, json,
};

struct Test {
    info: Info,
    places: places::Places,
}

fn number(params: &Value, key: &str) -> u64 {
    params[key].as_u64().unwrap_or_default()
}

fn sleep_for_ever() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Bytes past the helper, straight to standard output.
fn write_raw(bytes: &[u8]) {
    let mut output = std::io::stdout().lock();
    let _ = output.write_all(bytes);
    let _ = output.flush();
}

impl Plugin for Test {
    fn info(&self) -> Info {
        self.info.clone()
    }

    #[allow(clippy::too_many_lines)]
    fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
        match method {
            "test.pid" => Ok(json!(std::process::id())),
            "test.crash" => {
                eprintln!("\u{1b}[31mabout to crash\u{1b}[0m");
                std::process::exit(3);
            }
            // Reacts to cancelling.
            "test.wait" => loop {
                request.check_cancelled()?;
                std::thread::sleep(Duration::from_millis(1));
            },
            // Does not.
            "test.hang" => {
                request.progress(Progress::default())?;
                sleep_for_ever();
            }
            // Works without a result for a while, but says so.
            "test.slow" => {
                for step in 0..number(&params, "steps") {
                    std::thread::sleep(Duration::from_millis(number(&params, "pause")));
                    #[allow(clippy::cast_precision_loss)]
                    request.progress(Progress {
                        done: Some(step as f64),
                        total: None,
                        message: Some("a\u{7}b".to_owned()),
                    })?;
                }
                Ok(Value::Null)
            }
            "test.list" => {
                for index in 0..number(&params, "count") {
                    request.partial(json!([index, "x".repeat(1000)]))?;
                }
                Ok(Value::Null)
            }
            "test.upload" => {
                let mut buffer = vec![0; 100_000];
                let (mut size, mut sum) = (0_u64, 0_u64);
                loop {
                    let count = request.receive(&mut buffer)?;
                    if count == 0 {
                        return Ok(json!({ "size": size, "sum": sum }));
                    }
                    size += count as u64;
                    sum += buffer[..count]
                        .iter()
                        .map(|&byte| u64::from(byte))
                        .sum::<u64>();
                }
            }
            "test.password" => {
                let mut wrong = false;
                loop {
                    let password = request.password(Some("For\u{1b}[1m the test"), wrong)?;
                    if password == "zażółć" {
                        return Ok(json!("opened"));
                    }
                    wrong = true;
                }
            }
            "test.read" => {
                let source: lcmd_plugin::Source =
                    from_value(params["source"].clone()).map_err(|error| {
                        ErrorReply::new(ErrorCode::InvalidParams, error.to_string())
                    })?;
                let mut buffer = vec![0; usize::try_from(number(&params, "length")).unwrap()];
                let count = request.read(source.id, number(&params, "offset"), &mut buffer)?;
                request.send(&buffer[..count])?;
                Ok(json!(count))
            }
            "test.fail" => Err(ErrorReply::new(ErrorCode::NotFound, "no\u{7} such\nthing")),
            "test.chatter" => {
                for line in 0..number(&params, "lines") {
                    eprintln!("line {line}");
                }
                Ok(Value::Null)
            }
            "test.print" => {
                write_raw(b"Hello from a print statement\n");
                sleep_for_ever();
            }
            // Writes the bytes of its input past the protocol.
            "test.raw" => {
                let mut bytes = Vec::new();
                let mut buffer = vec![0; 100_000];
                loop {
                    let count = request.receive(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                }
                write_raw(&bytes);
                sleep_for_ever();
            }
            // Crashes and leaves a program behind that keeps the standard streams
            // open.
            #[allow(clippy::zombie_processes)]
            "test.child" => {
                let child = Command::new(std::env::current_exe().unwrap())
                    .arg("--hold")
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                // It would take requests from the shared input: end at once.
                eprintln!("child {}", child.id());
                std::process::exit(4);
            }
            _ if method.starts_with("filesystem.") => {
                places::call(&self.places, request, method, params)
            }
            _ if method.starts_with("viewer.") => viewers::call(request, method, params),
            _ if method.starts_with("metadata.") => {
                lcmd_plugin::metadata::call(&fields::Facts, request, method, params)
            }
            _ => lcmd_plugin::archive::call(&archives::Boxes, request, method, params),
        }
    }
}

fn main() {
    let mut info = Info::new("test.rust", "1.0", &["metadata", "archive", "filesystem"]);
    let mut ignore_end = false;
    let mut farewell = None;
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "--wrong-id" => "other".clone_into(&mut info.id),
            "--wrong-version" => "2.0".clone_into(&mut info.version),
            "--wrong-kinds" => info.provides.clear(),
            "--crash" => {
                eprintln!("no luck today");
                std::process::exit(7);
            }
            "--silent" => sleep_for_ever(),
            // A program left behind: runs until its input ends.
            "--hold" => {
                let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
                return;
            }
            "--talk-first" => write_raw(b"\x02\0\0\0\x01\x07\0\0\0{}"),
            "--leave" => {
                // Answers the handshake and ends.
                let mut header = [0; 9];
                std::io::stdin().read_exact(&mut header).unwrap();
                let answer = br#"{"type":"result","result":{"protocol":1,"id":"test.rust","version":"1.0","provides":["archive","filesystem","metadata"]}}"#;
                write_raw(&u32::try_from(answer.len()).unwrap().to_le_bytes());
                write_raw(&[1, 1, 0, 0, 0]);
                write_raw(answer);
                return;
            }
            "--ignore-end" => ignore_end = true,
            // What a plugin does at its end: here it leaves a file.
            file if file.starts_with("--farewell=") => {
                farewell = file.split_once('=').map(|(_, file)| file.to_owned());
            }
            // A plugin of its own for the viewer.
            "--viewer" => info = Info::new("test.viewer", "1.0", &["viewer"]),
            other => panic!("unknown argument {other}"),
        }
    }
    if let Err(error) = lcmd_plugin::serve(Test {
        info,
        places: places::Places::default(),
    }) {
        eprintln!("{error}");
    }
    if let Some(file) = farewell {
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(file, std::process::id().to_string()).unwrap();
    }
    if ignore_end {
        sleep_for_ever();
    }
}
