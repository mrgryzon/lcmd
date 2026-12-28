//! Finds plugins: a folder per plugin, named by its id, with a manifest.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use lcmd_plugin_protocol::Manifest;
use lcmd_plugin_protocol::manifest::{FILE_NAME, MAX_MANIFEST};

use crate::error::Problem;
use crate::text;

/// The most entries of a plugin folder that are looked at.
const MAX_ENTRIES: usize = 1000;

/// Whose plugins a folder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    User,
    System,
}

/// A folder with a folder for each plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginFolder {
    pub path: PathBuf,
    pub origin: Origin,
}

/// A plugin that was found; perhaps one that cannot be used.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundPlugin {
    /// The name of its folder, which the manifest must repeat.
    pub id: String,
    pub folder: PathBuf,
    pub origin: Origin,
    /// The manifest, or why the plugin cannot be used.
    pub manifest: Result<Manifest, Problem>,
}

impl FoundPlugin {
    /// The name to show: in `language` when the manifest has it, the id when the
    /// manifest is broken.
    pub fn name(&self, language: &str) -> String {
        self.manifest.as_ref().map_or_else(
            |_| text::clean(&self.id),
            |manifest| manifest.name_in(language).to_owned(),
        )
    }
}

/// The plugins in `folders`, sorted by id. Of several with the same id the one in
/// the first folder counts, also when it is broken. A folder that is missing or
/// cannot be read has no plugins.
pub fn find_plugins(folders: &[PluginFolder]) -> Vec<FoundPlugin> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(&folder.path) else {
            continue;
        };
        for entry in entries.flatten().take(MAX_ENTRIES) {
            let path = entry.path();
            let id = entry.file_name().to_string_lossy().into_owned();
            // `is_dir` follows links: a plugin under development may be linked.
            if id.starts_with('.') || !path.is_dir() || !seen.insert(id.clone()) {
                continue;
            }
            found.push(FoundPlugin {
                manifest: read_manifest(&path, &id),
                id,
                folder: path,
                origin: folder.origin,
            });
        }
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

fn read_manifest(folder: &Path, id: &str) -> Result<Manifest, Problem> {
    let path = folder.join(FILE_NAME);
    let broken = |reason: &str| Problem::Manifest(reason.to_owned());
    // Checked first: opening a named pipe would wait for ever.
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(broken("plugin.toml is not a file")),
        Err(error) => return Err(Problem::Manifest(format!("plugin.toml: {error}"))),
    }
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|file| file.take(MAX_MANIFEST as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| Problem::Manifest(format!("plugin.toml: {error}")))?;
    let manifest = Manifest::parse(&bytes)?;
    if manifest.id != id {
        return Err(Problem::Manifest(format!(
            "the id \"{}\" is not the name of the folder",
            manifest.id
        )));
    }
    Ok(manifest)
}
