//! A content plugin (WDX) as fields of files: [`Content`] calls the plugin, on its thread;
//! [`Fields`] answers lcmd's requests with it.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::Path;
use std::sync::Arc;

use lcmd_plugin::metadata::{self, Metadata, Subject, Values};
use lcmd_plugin::{ErrorCode, ErrorReply, Info, Plugin, Request, Value};

use crate::detect::{self, Detect, HEAD};
use crate::fields::{self, Field, MAX_PLUGIN_FIELDS};
use crate::native::wdx::Wdx;
use crate::worker::{Signals, State, Worker};

/// The id of the table in the manifest: part of the names lcmd stores for the fields.
pub const TABLE: &str = "wdx";

/// The plugin and what it said about itself. Lives on the thread of the [`Worker`].
pub struct Content {
    loaded: Result<Loaded, String>,
    signals: Arc<Signals>,
}

pub struct Loaded {
    plugin: Wdx,
    /// Those lcmd knows from the manifest, made in the same way.
    pub fields: Vec<Field>,
    /// How many there was no room for.
    pub left_out: usize,
    /// Which files it is for, if it says so in a way that is understood.
    pub detect: Option<Detect>,
}

impl Loaded {
    /// Loads the plugin at `path`, which keeps its settings in `ini`.
    pub fn new(path: &Path, ini: &str) -> Result<Self, String> {
        crate::binary::check(path)?;
        let plugin = Wdx::load(path, ini)?;
        let detect = plugin.detect_string();
        let (fields, left_out) = fields::fields(&plugin.fields(MAX_PLUGIN_FIELDS));
        Ok(Self {
            plugin,
            fields,
            left_out,
            detect: detect.and_then(|text| Detect::parse(&text.to_lossy())),
        })
    }
}

/// The file of a request.
struct Asked {
    path: String,
    name: String,
    size: Option<u64>,
    folder: bool,
}

impl Content {
    pub fn load(path: &Path, ini: &str, signals: &Arc<Signals>) -> Self {
        let loaded = Loaded::new(path, ini);
        if let Ok(loaded) = &loaded {
            let stopper = loaded.plugin.stopper();
            signals.stop_with(move || stopper.stop());
        }
        Self {
            loaded,
            signals: Arc::clone(signals),
        }
    }

    fn loaded(&self) -> Result<&Loaded, ErrorReply> {
        self.loaded.as_ref().map_err(|reason| {
            let text = format!("The Total Commander plugin cannot be loaded: {reason}");
            ErrorReply::new(ErrorCode::Internal, text)
        })
    }

    /// Whether the file is one for the plugin.
    fn is_for(&self, file: &Asked) -> Result<bool, ErrorReply> {
        let Some(detect) = &self.loaded()?.detect else {
            return Ok(true);
        };
        let extension = Path::new(&file.name).extension();
        let extension = extension.and_then(|extension| extension.to_str());
        let subject = detect::Subject {
            extension: extension.unwrap_or_default().to_uppercase(),
            size: file.size,
            head: &|| {
                if file.folder {
                    return Ok(Vec::new());
                }
                head(Path::new(&file.path))
            },
        };
        Ok(detect.matches(&subject)?)
    }

    fn value(&self, file: &Asked, id: &str) -> Result<Option<Value>, ErrorReply> {
        let loaded = self.loaded()?;
        let Some(field) = loaded.fields.iter().find(|field| field.id == id) else {
            // The plugin had it when it was installed.
            return Ok(None);
        };
        self.signals.begin_call(false);
        let value = loaded
            .plugin
            .value(&file.path, field.index, field.unit_index);
        let value = value.map_err(|_| {
            let text = "The plugin cannot be told the name of this file: it is an old one, and \
                 the name has characters it does not know.";
            ErrorReply::new(ErrorCode::Unsupported, text)
        })?;
        Ok(value.and_then(|value| field.value(&value)))
    }
}

/// The first bytes of a file.
fn head(path: &Path) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    // Opening a pipe or a device could take for ever.
    if fs::metadata(path)?.is_file() {
        File::open(path)?.take(HEAD as u64).read_to_end(&mut head)?;
    }
    Ok(head)
}

impl State for Content {
    /// A plugin has nothing open between two calls.
    fn reset(&mut self) {}

    fn end(&mut self) {
        if let Ok(loaded) = &self.loaded {
            loaded.plugin.unload();
        }
    }
}

/// Answers the requests about fields.
#[derive(Clone)]
pub struct Fields {
    pub info: Info,
    pub worker: Arc<Worker<Content>>,
}

impl Plugin for Fields {
    fn info(&self) -> Info {
        self.info.clone()
    }

    fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
        metadata::call(self, request, method, params)
    }
}

impl Metadata for Fields {
    fn read(&self, file: &Subject<'_>, wanted: &[String]) -> Result<Values, ErrorReply> {
        let path = file.source.path.clone().ok_or_else(|| {
            let text = "The plugin cannot be told the name of this file: it is not Unicode.";
            ErrorReply::new(ErrorCode::Unsupported, text)
        })?;
        let asked = Arc::new(Asked {
            path,
            name: file.source.name.clone(),
            size: file.source.size,
            folder: file.folder,
        });
        let turn = self.worker.turn(file.request)?;
        let own = Arc::clone(&asked);
        let mut values = Values::new();
        if !turn.run(None, move |content| content.is_for(&own))?? {
            return Ok(values);
        }
        for id in wanted {
            let (own, name) = (Arc::clone(&asked), id.clone());
            let value = turn.run(None, move |content| content.value(&own, &name))??;
            if let Some(value) = value {
                values.insert(id.clone(), value);
            }
        }
        Ok(values)
    }
}
