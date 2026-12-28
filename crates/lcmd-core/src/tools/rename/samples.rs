//! Sample rename scripts and presets for a new installation.
//!
//! They are added to the configuration once, when the configuration file is first
//! created (`ConfigStore::seed_new_install`); they are never part of the defaults, so
//! a user who deletes them does not get them back. The sources are in `samples/`.

use std::collections::BTreeMap;

use super::{RenamePreset, RenameScript, RenameStepConfig};

/// Prefix of every sample's name.
pub const SAMPLE_PREFIX: &str = "Sample: ";

const SAMPLES: [(&str, &str); 8] = [
    ("number files", include_str!("samples/number.rhai")),
    ("date prefix", include_str!("samples/date_prefix.rhai")),
    (
        "lower case, spaces to underscores",
        include_str!("samples/lower_underscores.rhai"),
    ),
    ("title case", include_str!("samples/title_case.rhai")),
    ("clean up names", include_str!("samples/clean_up.rhai")),
    (
        "swap artist and title",
        include_str!("samples/swap_artist_title.rhai"),
    ),
    (
        "normalise extensions",
        include_str!("samples/normalise_extensions.rhai"),
    ),
    (
        "keep unchanged unless large",
        include_str!("samples/large_files.rhai"),
    ),
];

/// The sample scripts, named `Sample: …`.
#[must_use]
pub fn sample_scripts() -> Vec<RenameScript> {
    SAMPLES
        .iter()
        .map(|(name, source)| RenameScript {
            name: format!("{SAMPLE_PREFIX}{name}"),
            source: (*source).to_owned(),
            extra: BTreeMap::new(),
        })
        .collect()
}

/// Name and name mask of the sample presets.
const PRESETS: [(&str, &str); 2] = [
    ("photos by date taken", "[=media.date_taken:Y-M-D h.m.s]"),
    (
        "music as track - title",
        "[=media.track:2] - [=media.title]",
    ),
];

/// The sample presets, named `Sample: …`: names from what photos and songs say
/// about themselves.
#[must_use]
pub fn sample_presets() -> Vec<RenamePreset> {
    PRESETS
        .iter()
        .map(|(name, mask)| RenamePreset {
            name: format!("{SAMPLE_PREFIX}{name}"),
            steps: vec![RenameStepConfig {
                mask: (*mask).to_owned(),
                ..RenameStepConfig::default()
            }],
            ..RenamePreset::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::rename::{RenamePipeline, RenamePlan, RenameSpec};
    use crate::script::ScriptEngine;
    use crate::{Attrs, Entry, EntryKind, Location};

    const MIB: u64 = 1024 * 1024;
    /// 2026-12-10 12:00:00 UTC.
    const DATE: u64 = 1_796_904_000;

    fn run(sample: &str, files: &[(&str, Option<u64>, bool)]) -> Vec<String> {
        let script = sample_scripts()
            .into_iter()
            .find(|script| script.name == format!("{SAMPLE_PREFIX}{sample}"))
            .expect("sample exists");
        let entries: Vec<Entry> = files
            .iter()
            .map(|(file, size, dated)| {
                let path = PathBuf::from(format!("/nonexistent-lcmd/dir/{file}"));
                Entry {
                    name: path.file_name().unwrap_or_default().to_os_string(),
                    location: Location::local(&path),
                    kind: EntryKind::File,
                    size: *size,
                    modified: dated.then(|| UNIX_EPOCH + Duration::from_secs(DATE)),
                    created: None,
                    attrs: Attrs::default(),
                    content_type: None,
                    extra: crate::Properties::default(),
                }
            })
            .collect();
        let pipeline = RenamePipeline {
            steps: vec![RenameSpec::default()],
            script: Some(script.source),
        };
        let plan = RenamePlan::build_pipeline(&entries, &pipeline, &ScriptEngine::new());
        plan.items
            .iter()
            .map(|item| {
                item.error.clone().unwrap_or_else(|| {
                    item.to
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
            })
            .collect()
    }

    fn files(names: &[&'static str]) -> Vec<(&'static str, Option<u64>, bool)> {
        names.iter().map(|name| (*name, Some(10), true)).collect()
    }

    #[test]
    fn names_are_unique_and_prefixed() {
        let scripts = sample_scripts();
        assert!((6..=8).contains(&scripts.len()));
        for preset in sample_presets() {
            assert!(preset.name.starts_with(SAMPLE_PREFIX));
            assert_eq!(preset.steps.len(), 1);
        }
        let names: HashSet<_> = scripts.iter().map(|script| script.name.clone()).collect();
        assert_eq!(names.len(), scripts.len());
        assert!(scripts.iter().all(|s| s.name.starts_with(SAMPLE_PREFIX)));
        assert!(scripts.iter().all(|s| s.source.starts_with("//")));
    }

    #[test]
    fn number_files() {
        assert_eq!(
            run("number files", &files(&["photo.jpg", "x.PNG", "noext"])),
            ["photo_001.jpg", "x_002.PNG", "noext_003"]
        );
        let many: Vec<_> = (0..1000).map(|_| ("a.b", Some(1), true)).collect();
        assert_eq!(run("number files", &many)[0], "a_0001.b");
    }

    #[test]
    fn date_prefix() {
        assert_eq!(
            run(
                "date prefix",
                &[
                    ("report.pdf", Some(1), true),
                    ("undated.txt", Some(1), false)
                ]
            ),
            ["2026-12-10 report.pdf", "undated.txt"]
        );
    }

    #[test]
    fn lower_case_with_underscores() {
        assert_eq!(
            run(
                "lower case, spaces to underscores",
                &files(&["My Holiday Photo.JPG", "already_ok.txt"])
            ),
            ["my_holiday_photo.jpg", "already_ok.txt"]
        );
    }

    #[test]
    fn title_case() {
        assert_eq!(
            run(
                "title case",
                &files(&["my HOLIDAY photo.JPG", "readme", "a  b.TXT"])
            ),
            ["My Holiday Photo.jpg", "Readme", "A  B.txt"]
        );
    }

    #[test]
    fn clean_up_names() {
        assert_eq!(
            run(
                "clean up names",
                &files(&[
                    "a:b?  *draft*  .txt",
                    "x__y--z   w.md",
                    "fine.txt",
                    "  pad .c"
                ])
            ),
            ["ab draft.txt", "x_y-z w.md", "fine.txt", "pad.c"]
        );
    }

    #[test]
    fn swap_artist_and_title() {
        assert_eq!(
            run(
                "swap artist and title",
                &files(&["Artist - Title.mp3", "NoSeparator.mp3", "A - B - C.mp3"])
            ),
            ["Title - Artist.mp3", "NoSeparator.mp3", "A - B - C.mp3"]
        );
    }

    #[test]
    fn normalise_extensions() {
        assert_eq!(
            run(
                "normalise extensions",
                &files(&["a.jpeg", "b.JPG", "c.htm", "d.TXT", "e", "f.tar.GZ"])
            ),
            ["a.jpg", "b.jpg", "c.html", "d.txt", "e", "f.tar.gz"]
        );
    }

    #[test]
    fn keep_unchanged_unless_large() {
        assert_eq!(
            run(
                "keep unchanged unless large",
                &[
                    ("video.mp4", Some(2 * MIB), true),
                    ("exact.bin", Some(MIB), true),
                    ("small.txt", Some(5), true),
                    ("unknown.dat", None, true),
                    ("big", Some(MIB + 1), true),
                ]
            ),
            [
                "video (large).mp4",
                "exact.bin",
                "small.txt",
                "unknown.dat",
                "big (large)"
            ]
        );
    }
}
