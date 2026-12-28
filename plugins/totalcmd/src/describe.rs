//! What a plugin can tell only when it runs: the fields of a content plugin, and what a
//! packer plugin can write. `install` starts this program again for that, so that a plugin
//! that crashes or hangs takes only that process with it.
//!
//! The answer is a line of JSON in a file. It comes from a process with the plugin in it, so
//! it is untrusted.

use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use lcmd_plugin::{Value, json};

use crate::content::Loaded;
use crate::exports::Kind;
use crate::native::system;
use crate::native::wcx::{Abilities, Wcx};
use crate::worker::Signals;
use crate::{CONTENT_INI, PACKER_INI, SETTINGS, fields, process};

/// How long a plugin may take; the first start of Wine takes some seconds itself.
pub const LIMIT: Duration = Duration::from_secs(30);
#[cfg(unix)]
pub const LIMIT_WINE: Duration = Duration::from_mins(1);
/// The longest answer.
const MAX_ANSWER: u64 = 1024 * 1024;
/// The file with the answer, in the folder of the plugin.
const ANSWER: &str = "described.json";

/// The word for the command line; `None`: such a plugin need not be asked.
fn word(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Packer => Some("packer"),
        Kind::Content => Some("content"),
        Kind::FileSystem => None,
    }
}

pub fn kind(word: &str) -> Option<Kind> {
    [Kind::Packer, Kind::Content]
        .into_iter()
        .find(|kind| self::word(*kind) == Some(word))
}

/// What a content plugin has said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    /// Each with its id, label, type and unit.
    pub fields: Vec<[Option<String>; 4]>,
    pub left_out: u64,
    /// The extensions of its files in lower case, when no others are for it.
    pub extensions: Option<Vec<String>>,
}

/// In the process of its own: loads the plugin and writes what it says to standard output.
/// The current folder is that of the installed plugin.
pub fn tell(kind: Kind, plugin: &Path) -> Result<(), String> {
    let failed = |error: std::io::Error| error.to_string();
    let mut output = system::take_streams().map_err(failed)?.output;
    system::crash_without_dialog();
    let folder = std::env::current_dir().map_err(failed)?;
    let settings = folder.join(SETTINGS);
    let _ = fs::create_dir_all(&settings);
    let plugin = folder.join(plugin);
    let ini = |name| {
        let ini = settings.join(name);
        ini.to_str().unwrap_or_default().to_owned()
    };
    let answer = match kind {
        Kind::Content => Loaded::new(&plugin, &ini(CONTENT_INI)).map(|loaded| {
            let extensions = loaded.detect.and_then(|detect| detect.extensions());
            let fields: Vec<Value> = loaded
                .fields
                .iter()
                .map(|field| json!([field.id, field.label, fields::word(field.kind), field.unit]))
                .collect();
            json!({ "fields": fields, "left_out": loaded.left_out, "extensions": extensions })
        }),
        _ => crate::binary::check(&plugin)
            .and_then(|()| Wcx::load(&plugin, &ini(PACKER_INI), Arc::<Signals>::default()))
            .map(|plugin| {
                let can = plugin.abilities();
                json!({
                    "create": can.create, "add": can.add,
                    "delete": can.delete, "encrypt": can.encrypt,
                })
            }),
    };
    let answer = answer.unwrap_or_else(|reason| json!({ "error": reason }));
    writeln!(output, "{answer}").map_err(failed)
}

/// Asks the plugin `file` in the folder `new` of an installed plugin. `command` starts this
/// program, or its Windows build in Wine.
fn ask(
    mut command: Command,
    kind: Kind,
    new: &Path,
    file: &str,
    limit: Duration,
) -> Result<Value, String> {
    let path = new.join(ANSWER);
    let failed = |error: std::io::Error| format!("{}: {error}", path.display());
    // A file and no pipe, which a program the plugin starts could keep open.
    let output = File::create(&path).map_err(failed)?;
    command
        .arg("describe")
        .arg(word(kind).unwrap_or_default())
        .arg(file)
        .current_dir(new)
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(Stdio::null());
    let child = command.spawn();
    let mut child = child.map_err(|error| format!("lcmd-totalcmd cannot be started: {error}"))?;
    let status = process::wait(&mut child, limit);
    if status.is_none() {
        process::end(&mut child);
    }
    let mut answer = Vec::new();
    File::open(&path)
        .and_then(|file| file.take(MAX_ANSWER + 1).read_to_end(&mut answer))
        .map_err(failed)?;
    fs::remove_file(&path).map_err(failed)?;
    // Saved nothing: `serve` makes the folder again.
    let _ = fs::remove_dir(new.join(SETTINGS));
    // A plugin that crashes at its end has told everything before.
    let text = std::str::from_utf8(&answer).ok();
    let text = text.filter(|text| text.ends_with('\n') && text.len() as u64 <= MAX_ANSWER);
    let value: Option<Value> = text.and_then(|text| text.parse().ok());
    match (value, status) {
        (Some(value), _) => match value["error"].as_str() {
            Some(reason) => Err(format!("The plugin cannot be loaded: {reason}")),
            None => Ok(value),
        },
        (None, None) => Err(format!(
            "The plugin was stopped, as it did not answer within {} seconds. A plugin that only \
             is slow gets more with --time-limit SECONDS.",
            limit.as_secs()
        )),
        (None, Some(status)) => Err(format!("The plugin has crashed ({status}).")),
    }
}

/// The plugin to ask, and how.
pub struct Question<'a> {
    pub kind: Kind,
    /// The folder of the installed plugin.
    pub folder: &'a Path,
    /// The plugin in it.
    pub file: &'a str,
    /// This program in the folder.
    pub program: PathBuf,
    /// The Wine for a plugin for Windows.
    #[cfg(unix)]
    pub wine: Option<crate::wine::prefix::Wine>,
    pub limit: Option<Duration>,
}

impl Question<'_> {
    fn ask(&self) -> Result<Value, String> {
        #[cfg(unix)]
        if let Some(wine) = &self.wine {
            let _keeper = crate::wine::prefix::Keeper::start(wine)?;
            let _lock = wine.enter()?;
            let mut command = wine.command();
            command.arg(self.folder.join(crate::wine::PROGRAM));
            let limit = self.limit.unwrap_or(LIMIT_WINE);
            return ask(command, self.kind, self.folder, self.file, limit);
        }
        let command = Command::new(&self.program);
        let limit = self.limit.unwrap_or(LIMIT);
        ask(command, self.kind, self.folder, self.file, limit)
    }

    pub fn fields(&self) -> Result<Content, String> {
        read_fields(&self.ask()?).ok_or_else(|| "The plugin gives no sensible answer.".into())
    }

    pub fn abilities(&self) -> Result<Abilities, String> {
        let answer = self.ask()?;
        let can = |what: &str| answer[what] == true;
        Ok(Abilities {
            create: can("create"),
            add: can("add"),
            delete: can("delete"),
            encrypt: can("encrypt"),
        })
    }
}

/// The manifest, made of it, is checked like any other.
fn read_fields(answer: &Value) -> Option<Content> {
    let texts = |value: &Value| -> Option<Vec<Option<String>>> {
        let texts = value.as_array()?.iter();
        Some(texts.map(|text| text.as_str().map(str::to_owned)).collect())
    };
    let fields = answer["fields"].as_array()?.iter();
    let fields: Option<Vec<[Option<String>; 4]>> =
        fields.map(|field| texts(field)?.try_into().ok()).collect();
    let extensions = match &answer["extensions"] {
        Value::Null => None,
        list => Some(texts(list)?.into_iter().collect::<Option<Vec<_>>>()?),
    };
    Some(Content {
        fields: fields?,
        left_out: answer["left_out"].as_u64()?,
        extensions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_that_makes_no_sense_is_refused() {
        let good = json!({
            "fields": [["a", "A", "text", null], ["b", "B", "number", "s"]],
            "left_out": 2, "extensions": ["mp3"],
        });
        let found = read_fields(&good).unwrap();
        assert_eq!((found.fields.len(), found.left_out), (2, 2));
        assert_eq!(found.fields[1][3].as_deref(), Some("s"));
        assert_eq!(found.extensions, Some(vec!["mp3".to_owned()]));
        for (key, value) in [
            ("fields", json!(null)),
            ("fields", json!(["a"])),
            ("fields", json!([["a"]])),
            ("left_out", json!(-1)),
            ("extensions", json!([5])),
            ("extensions", json!("mp3")),
        ] {
            let mut bad = good.clone();
            bad[key] = value;
            assert_eq!(read_fields(&bad), None, "{bad}");
        }
        assert_eq!(read_fields(&json!([])), None);
    }

    #[test]
    fn only_kinds_that_must_run_have_a_word() {
        assert_eq!(kind("packer"), Some(Kind::Packer));
        assert_eq!(kind("content"), Some(Kind::Content));
        assert_eq!(kind(""), None);
        assert_eq!(kind("files"), None);
    }
}
