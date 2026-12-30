#[cfg(all(test, target_os = "linux"))]
mod failure_tests;
mod files;
mod migrate;
pub(crate) mod plugin_settings;
mod plugins;
pub mod portable;
pub mod removal;
mod schema;
mod settings;
mod store;
mod user_commands;
mod view_memory;

pub use files::{ConfigFile, SECTIONS, Section, file_for};
pub use migrate::{CURRENT_CONFIG_VERSION, MigrationError, migrate};
pub use plugin_settings::{
    PluginAnswers, PluginPasswords, PluginSettingError, PluginSettingsConfig, SavedForPlugin,
};
pub use plugins::{PluginsConfig, TrustedPlugin};
pub use schema::{
    ACCENT_COLORS, AdminCopyOwner, AppearanceConfig, ArchivesConfig, AssociationConfig,
    BookmarkConfig, ColorRuleConfig, ColumnAlign, ColumnConfig, CommandLineOutput, CommentStorage,
    CommentsConfig, Config, CustomColumnConfig, DEFAULT_THUMBNAIL_SIZE, ExtensionDisplay,
    FROM_SKIN, FileOpsConfig, FontsConfig, GeneralConfig, InterfaceConfig, KeymapConfig,
    LayoutConfig, LegacyEncoding, NetworkConfig, NotificationMode, PanelsConfig, PlacesConfig,
    RightClick, SearchConfig, SpaceAction, THUMBNAIL_SIZES, TerminalColorScheme, TerminalConfig,
    ToolWindowsConfig, UpdateChannel, UpdatesConfig, ViewModeConfig, ViewerConfig,
    ViewerImageScale, ViewerOpenIn, ZipNameEncoding, is_custom_view, next_custom_view,
    snap_thumbnail_size, step_thumbnail_size,
};
pub use settings::{CapabilityRequirement, Setting, SettingKind, SettingsPage, SettingsSchema};
pub use store::{ConfigError, ConfigStore, resolve_config_dir, resolve_state_dir};
pub(crate) use store::{atomic_write, keep_copy};
pub use user_commands::{
    RunMode, UserCommandConfig, UserCommandKind, UserCommandProblem, WorkingFolder,
    check_user_commands, suggest_user_command_id,
};
pub use view_memory::{RememberedView, VIEW_MEMORY_LIMIT, ViewMemoryConfig, ViewPlace, view_key};
