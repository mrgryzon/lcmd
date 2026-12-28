//! The view last chosen by hand for each file type, in the viewer and in
//! Quick View (`[view_memory]` in `state.toml`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

/// File types remembered per place; the one used longest ago is dropped first.
pub const VIEW_MEMORY_LIMIT: usize = 200;

/// Longer "extensions" are not file types.
const MAX_KEY_CHARS: usize = 32;

/// The longest name of a plugin's view.
const MAX_PLUGIN_KEY: usize = 128;

/// Compressors whose extension after `.tar` makes one type of the two.
const TAR_COMPRESSORS: &[&str] = &["bz2", "gz", "lz", "lz4", "lzma", "xz", "z", "zst", "zstd"];

/// Where a view is chosen: each remembers on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewPlace {
    Viewer,
    QuickView,
}

/// A view of the viewer as it is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RememberedView {
    Text,
    Formatted,
    Hex,
    /// The file rendered (a picture, a Markdown document); older files call
    /// it "image".
    Preview,
    Metadata,
    /// A view of a viewer plugin, by its name `plugin.<plugin>.<table>`.
    Plugin(String),
}

impl RememberedView {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Plugin(key) => key,
            Self::Text => "text",
            Self::Formatted => "formatted",
            Self::Hex => "hex",
            Self::Preview => "preview",
            Self::Metadata => "metadata",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        if text == "image" {
            return Some(Self::Preview);
        }
        if text.len() <= MAX_PLUGIN_KEY && text.starts_with("plugin.") {
            return Some(Self::Plugin(text.to_owned()));
        }
        [
            Self::Text,
            Self::Formatted,
            Self::Hex,
            Self::Preview,
            Self::Metadata,
        ]
        .into_iter()
        .find(|view| view.as_str() == text)
    }
}

/// The type a file name is remembered under: its extension in lower case
/// (`tar.gz` and the like as one), or `None` for a name without one (also a
/// dotfile such as `.profile`), which is not remembered.
#[must_use]
pub fn view_key(name: &str) -> Option<String> {
    let path = Path::new(name);
    let extension = path.extension()?.to_str()?.to_lowercase();
    if extension.is_empty() || extension.chars().count() > MAX_KEY_CHARS {
        return None;
    }
    let tar = TAR_COMPRESSORS.contains(&extension.as_str())
        && path
            .file_stem()
            .and_then(|stem| Path::new(stem).extension())
            .is_some_and(|inner| inner.eq_ignore_ascii_case("tar"));
    Some(if tar {
        format!("tar.{extension}")
    } else {
        extension
    })
}

/// The remembered views: per place, pairs of file type and view, the one used
/// longest ago first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewMemoryConfig {
    #[serde(deserialize_with = "pairs")]
    pub viewer: Vec<(String, String)>,
    #[serde(deserialize_with = "pairs")]
    pub quick_view: Vec<(String, String)>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// Reads the pairs, skipping what is not one: a damaged entry must not cost
/// the rest of the configuration.
fn pairs<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<(String, String)>, D::Error> {
    let value = toml::Value::deserialize(deserializer)?;
    let mut pairs: Vec<(String, String)> = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pair| match pair.as_array()?.as_slice() {
            [key, view] => Some((key.as_str()?.to_owned(), view.as_str()?.to_owned())),
            _ => None,
        })
        .collect();
    pairs.drain(..pairs.len().saturating_sub(VIEW_MEMORY_LIMIT));
    Ok(pairs)
}

impl ViewMemoryConfig {
    fn list(&mut self, place: ViewPlace) -> &mut Vec<(String, String)> {
        match place {
            ViewPlace::Viewer => &mut self.viewer,
            ViewPlace::QuickView => &mut self.quick_view,
        }
    }

    /// The view remembered for `key`, which becomes the one used last. A value
    /// this version does not know counts as none.
    pub fn recall(&mut self, place: ViewPlace, key: &str) -> Option<RememberedView> {
        let list = self.list(place);
        let index = list.iter().position(|(known, _)| known == key)?;
        let view = RememberedView::parse(&list[index].1)?;
        list[index..].rotate_left(1);
        Some(view)
    }

    /// Records that the user chose `view` for `key`. The view lcmd chooses
    /// anyway (`normal`) forgets the type instead. Returns whether anything
    /// changed.
    pub fn choose(
        &mut self,
        place: ViewPlace,
        key: &str,
        view: &RememberedView,
        normal: bool,
    ) -> bool {
        let list = self.list(place);
        let index = list.iter().position(|(known, _)| known == key);
        if normal {
            return index.map(|index| list.remove(index)).is_some();
        }
        let entry = (key.to_owned(), view.as_str().to_owned());
        if list.last() == Some(&entry) {
            return false;
        }
        if let Some(index) = index {
            list.remove(index);
        }
        list.push(entry);
        list.drain(..list.len().saturating_sub(VIEW_MEMORY_LIMIT));
        true
    }

    /// Whether nothing is remembered in either place.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.viewer.is_empty() && self.quick_view.is_empty()
    }

    /// Forgets every type in both places.
    pub fn clear(&mut self) {
        self.viewer.clear();
        self.quick_view.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigStore;

    #[test]
    fn keys_are_lower_case_extensions() {
        for (name, key) in [
            ("photo.JPG", Some("jpg")),
            ("a.b.json", Some("json")),
            ("backup.tar.gz", Some("tar.gz")),
            ("BACKUP.TAR.XZ", Some("tar.xz")),
            ("notes.gz", Some("gz")),
            ("backup.tar.txt", Some("txt")),
            (".config.toml", Some("toml")),
            (".tar.gz", Some("gz")),
            ("Makefile", None),
            (".profile", None),
            ("trailing.", None),
            ("", None),
            ("a.abcdefghijklmnopqrstuvwxyzabcdefgh", None),
        ] {
            assert_eq!(view_key(name).as_deref(), key, "{name}");
        }
    }

    #[test]
    fn choices_are_kept_per_place_and_the_normal_one_forgets() {
        use RememberedView::{Hex, Metadata, Text};
        let mut memory = ViewMemoryConfig::default();
        assert!(memory.choose(ViewPlace::Viewer, "txt", &Hex, false));
        assert!(!memory.choose(ViewPlace::Viewer, "txt", &Hex, false));
        assert!(memory.choose(ViewPlace::QuickView, "txt", &Metadata, false));
        assert_eq!(memory.recall(ViewPlace::Viewer, "txt"), Some(Hex));
        assert_eq!(memory.recall(ViewPlace::QuickView, "txt"), Some(Metadata));
        assert!(memory.choose(ViewPlace::Viewer, "txt", &Text, true));
        assert!(!memory.choose(ViewPlace::Viewer, "txt", &Text, true));
        assert_eq!(memory.recall(ViewPlace::Viewer, "txt"), None);
        assert!(!memory.is_empty());
        memory.clear();
        assert!(memory.is_empty());
    }

    #[test]
    fn the_type_used_longest_ago_is_dropped() {
        let mut memory = ViewMemoryConfig::default();
        let hex = RememberedView::Hex;
        for number in 0..VIEW_MEMORY_LIMIT {
            memory.choose(ViewPlace::Viewer, &number.to_string(), &hex, false);
        }
        // Using the oldest one keeps it.
        assert_eq!(memory.recall(ViewPlace::Viewer, "0"), Some(hex.clone()));
        memory.choose(ViewPlace::Viewer, "new", &hex, false);
        assert_eq!(memory.viewer.len(), VIEW_MEMORY_LIMIT);
        assert_eq!(memory.recall(ViewPlace::Viewer, "1"), None);
        assert_eq!(memory.recall(ViewPlace::Viewer, "0"), Some(hex.clone()));
        assert_eq!(memory.quick_view.len(), 0);
    }

    #[test]
    fn the_image_view_of_older_versions_is_the_preview() {
        let mut memory = ViewMemoryConfig {
            viewer: vec![("png".into(), "image".into())],
            ..ViewMemoryConfig::default()
        };
        assert_eq!(
            memory.recall(ViewPlace::Viewer, "png"),
            Some(RememberedView::Preview)
        );
        assert!(memory.choose(ViewPlace::Viewer, "png", &RememberedView::Preview, false));
        assert_eq!(memory.viewer, [("png".into(), "preview".into())]);
    }

    #[test]
    fn a_view_of_a_plugin_is_kept_by_its_name() {
        let mut memory = ViewMemoryConfig::default();
        let view = RememberedView::Plugin("plugin.org.example.qoi.qoi".into());
        assert!(memory.choose(ViewPlace::Viewer, "qoi", &view, false));
        assert_eq!(memory.recall(ViewPlace::Viewer, "qoi"), Some(view));
        memory.viewer[0].1 = format!("plugin.{}", "x".repeat(MAX_PLUGIN_KEY));
        assert_eq!(memory.recall(ViewPlace::Viewer, "qoi"), None);
    }

    #[test]
    fn unknown_and_damaged_entries_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("state.toml"),
            "[view_memory]\nviewer = [[\"a\", \"hologram\"], 3, [\"b\"], [\"c\", \"hex\"]]\n\
             quick_view = \"nonsense\"\n",
        )
        .unwrap();
        let mut store = ConfigStore::open_at(directory.path()).unwrap();
        assert_eq!(store.diagnostic(), None);
        let memory = &mut store.config_mut().view_memory;
        assert_eq!(memory.recall(ViewPlace::Viewer, "a"), None);
        assert_eq!(
            memory.recall(ViewPlace::Viewer, "c"),
            Some(RememberedView::Hex)
        );
        assert_eq!(memory.quick_view.len(), 0);
        store.save().unwrap();
        let reopened = ConfigStore::open_at(directory.path()).unwrap();
        assert_eq!(reopened.config().view_memory, store.config().view_memory);
    }
}
