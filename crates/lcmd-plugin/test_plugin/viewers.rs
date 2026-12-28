//! The viewer of the test plugin in Rust (`--viewer`): a file whose name starts
//! with "helper" is answered through `lcmd_plugin::viewer`, every other file is
//! a script in JSON of what to send (see `tests/python/viewer_plugin.py`).

use std::io::Read as _;
use std::time::Duration;

use lcmd_plugin::viewer::{self, Picture, Shown, Subject, Viewer};
use lcmd_plugin::{ErrorCode, ErrorReply, Progress, Request, Source, Value, from_value, json};

struct Helper;

fn words(file: &Subject<'_>) -> Result<Vec<String>, ErrorReply> {
    let mut text = String::new();
    file.open()?.read_to_string(&mut text)?;
    Ok(text.split_whitespace().map(str::to_owned).collect())
}

impl Viewer for Helper {
    fn picture(&self, file: &Subject<'_>, _: Option<u32>) -> Result<Picture, ErrorReply> {
        let size: Vec<u32> = words(file)?
            .iter()
            .filter_map(|word| word.trim_matches(['[', ']', ',']).parse().ok())
            .collect();
        let (width, height) = match size[..] {
            [width, height] => (width, height),
            _ => (2, 2),
        };
        let red = [255, 0, 0, 255].repeat((width * height) as usize);
        Ok(Picture::rgba(width, height, false, red))
    }

    fn show(&self, file: &Subject<'_>) -> Result<Shown, ErrorReply> {
        let words = words(file)?;
        let name = file.source.name.as_str();
        let row = |word: &String| [word.clone(), word.len().to_string()];
        Ok(if name.ends_with("table") {
            Shown::table(
                vec!["Word".into(), "Length".into()],
                words.iter().map(|word| Vec::from(row(word))).collect(),
            )
        } else if name.ends_with("rows") {
            Shown::rows(words.iter().map(row).collect())
        } else if name.ends_with("markdown") {
            Shown::markdown(format!("# {}", words.join(" ")))
        } else {
            Shown::Text {
                text: words.join("\n") + "\n",
                spans: vec![(0, 0, 1, "keyword".into())],
                more: false,
            }
        })
    }
}

pub fn call(request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
    let source: Source = from_value(params["source"].clone())
        .map_err(|error| ErrorReply::new(ErrorCode::InvalidParams, error.to_string()))?;
    if source.name.starts_with("helper") {
        return viewer::call(&Helper, request, method, params);
    }
    let subject = Subject {
        request,
        provider: String::new(),
        source,
    };
    let mut script = Vec::new();
    subject.open()?.read_to_end(&mut script)?;
    let script: Value = serde_json::from_slice(&script)
        .map_err(|error| ErrorReply::new(ErrorCode::InvalidData, error.to_string()))?;
    for part in script["partials"].as_array().into_iter().flatten() {
        request.partial(part.clone())?;
    }
    if let Some(data) = script["data"].as_str() {
        request.send(data.as_bytes())?;
    }
    if let Some(hex) = script["hex"].as_str() {
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .filter_map(|at| u8::from_str_radix(&hex[2 * at..2 * at + 2], 16).ok())
            .collect();
        request.send(&bytes)?;
    }
    let mut left = script["fill"].as_u64().unwrap_or(0);
    let filling = vec![b'a'; 256 * 1024];
    while left > 0 {
        let size = usize::try_from(left).map_or(filling.len(), |left| left.min(filling.len()));
        request.send(&filling[..size])?;
        left -= size as u64;
    }
    if let (Some(count), Some(width)) = (script["rows"][0].as_u64(), script["rows"][1].as_u64()) {
        for start in (0..count).step_by(500) {
            let rows: Vec<Vec<String>> = (start..count.min(start + 500))
                .map(|number| vec![number.to_string(); usize::try_from(width).unwrap_or(0)])
                .collect();
            request.partial(json!({ "rows": rows }))?;
        }
    }
    match script["then"].as_str() {
        Some("crash") => std::process::exit(3),
        Some("hang") => loop {
            std::thread::sleep(Duration::from_secs(3600));
        },
        Some("wait") => loop {
            request.progress(Progress::default())?;
            std::thread::sleep(Duration::from_millis(20));
        },
        Some("fail") => Err(ErrorReply::new(
            ErrorCode::InvalidData,
            "not\u{7} a picture",
        )),
        _ => Ok(script.get("reply").cloned().unwrap_or_else(|| json!({}))),
    }
}
