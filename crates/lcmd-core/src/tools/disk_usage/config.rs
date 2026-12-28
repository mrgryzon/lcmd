//! The remembered options of the disk usage dialog (`[disk_usage]` in the config).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{DEFAULT_TOP, LinkPolicy, MountPolicy, SizeMeasure, UsageMode, UsageOptions};
use crate::Location;

/// The fewest items the dialog lets the user list.
pub const MIN_TOP: usize = 5;
/// The most items the dialog lets the user list.
pub const MAX_TOP: usize = 500;

/// What the disk usage dialog started with last time. The folder is not stored: the
/// dialog always starts at the active panel. Unknown values in the file fall back to
/// the defaults, and `top` is clamped to [`MIN_TOP`]..=[`MAX_TOP`] when used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskUsageConfig {
    /// How many items to list before the "Others" row.
    pub top: u32,
    pub mode: UsageMode,
    pub links: LinkPolicy,
    pub mounts: MountPolicy,
    pub measure: SizeMeasure,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for DiskUsageConfig {
    fn default() -> Self {
        Self {
            top: u32::try_from(DEFAULT_TOP).unwrap_or(20),
            mode: UsageMode::default(),
            links: LinkPolicy::default(),
            mounts: MountPolicy::default(),
            measure: SizeMeasure::default(),
            extra: BTreeMap::new(),
        }
    }
}

impl DiskUsageConfig {
    /// The number of listed items, within the limits of the dialog.
    #[must_use]
    pub fn top(&self) -> usize {
        usize::try_from(self.top)
            .unwrap_or(MAX_TOP)
            .clamp(MIN_TOP, MAX_TOP)
    }

    /// The scan options for `root` with the remembered choices.
    #[must_use]
    pub fn options(&self, root: Location) -> UsageOptions {
        UsageOptions {
            top: self.top(),
            mode: self.mode,
            links: self.links,
            mounts: self.mounts,
            measure: self.measure,
            ..UsageOptions::new(root)
        }
    }

    /// Remembers the choices of `options` (the root is not stored).
    pub fn remember(&mut self, options: &UsageOptions) {
        self.top = u32::try_from(options.top.clamp(MIN_TOP, MAX_TOP)).unwrap_or(self.top);
        self.mode = options.mode;
        self.links = options.links;
        self.mounts = options.mounts;
        self.measure = options.measure;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_documented_ones() {
        let config = DiskUsageConfig::default();
        assert_eq!(config.top(), 20);
        assert_eq!(config.mode, UsageMode::Children);
        assert_eq!(config.links, LinkPolicy::DontFollow);
        assert_eq!(config.mounts, MountPolicy::StayOnFileSystem);
        assert_eq!(config.measure, SizeMeasure::Apparent);
        let config: crate::Config = toml::from_str("").unwrap();
        assert_eq!(config.disk_usage, DiskUsageConfig::default());
    }

    #[test]
    fn round_trips_through_toml() {
        let config = crate::Config {
            disk_usage: DiskUsageConfig {
                top: 40,
                mode: UsageMode::AnyLevel,
                links: LinkPolicy::Follow,
                mounts: MountPolicy::Skip,
                measure: SizeMeasure::Allocated,
                extra: BTreeMap::new(),
            },
            ..crate::Config::default()
        };
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("[disk_usage]"), "{text}");
        assert!(text.contains("mode = \"any_level\""), "{text}");
        let back: crate::Config = toml::from_str(&text).unwrap();
        assert_eq!(back.disk_usage, config.disk_usage);
    }

    #[test]
    fn unknown_values_fall_back_and_top_is_clamped() {
        let config: crate::Config = toml::from_str(
            "[disk_usage]\ntop = 100000\nmode = \"sideways\"\nmounts = \"cross\"\nmeasure = \"huh\"\n",
        )
        .unwrap();
        let config = config.disk_usage;
        assert_eq!(config.top(), MAX_TOP);
        assert_eq!(config.mode, UsageMode::Children);
        assert_eq!(config.mounts, MountPolicy::Cross);
        assert_eq!(config.measure, SizeMeasure::Apparent);
        let small = DiskUsageConfig {
            top: 0,
            ..DiskUsageConfig::default()
        };
        assert_eq!(small.top(), MIN_TOP);
    }

    #[test]
    fn saved_measure_is_kept() {
        let config: crate::Config =
            toml::from_str("[disk_usage]\nmeasure = \"allocated\"\n").unwrap();
        assert_eq!(config.disk_usage.measure, SizeMeasure::Allocated);
        let config: crate::Config =
            toml::from_str("[disk_usage]\nmeasure = \"apparent\"\n").unwrap();
        assert_eq!(config.disk_usage.measure, SizeMeasure::Apparent);
    }

    #[test]
    fn options_and_remember_agree() {
        let mut config = DiskUsageConfig::default();
        let mut options = config.options(Location::local("/data"));
        assert_eq!(options.top, 20);
        options.mode = UsageMode::AnyLevel;
        options.mounts = MountPolicy::Cross;
        options.top = 7;
        config.remember(&options);
        assert_eq!(config.options(Location::local("/data")), options);
    }
}
