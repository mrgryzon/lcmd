#![cfg_attr(not(windows), forbid(unsafe_code))]
#![allow(
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::must_use_candidate,
    clippy::struct_excessive_bools,
    clippy::too_many_lines
)]

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod appearance;
pub mod config;
pub mod diagnostics;
pub mod fileops;
pub mod mask;
pub mod model;
pub mod network;
pub mod pattern;
pub mod platform;
pub mod script;
#[cfg(test)]
pub(crate) mod test_util;
pub mod third_party;
pub mod tools;
pub mod vfs;

// Compatibility re-exports: the modules moved into the area folders above
// (`model`, `fileops`, `tools`, `platform`) stay reachable under their old
// paths (`lcmd_core::ops`, `crate::state`, …), so callers did not change.
pub use lcmd_vfs::shown_name;
pub use lcmd_vfs::temp::is_unfinished_here;
pub use lcmd_vfs::{
    denial, diagnosis, entry, error, file_id, i18n, job_scope, location, plural, property, secret,
    units,
};
pub use lcmd_vfs::{n_, nc_};

pub use fileops::{
    checksum, coding, comments, jobs, names, open_temp, ops, perms, plain_error, plugin_command,
    policy, save, split, trash, undo, unfinished,
};
pub use lcmd_formats::{code_page, image, tar_headers};
pub use model::{
    address, auto_panels, clipboard_files, clipboard_text, command, context_menu, custom_columns,
    grid_nav, name_order, optional_columns, places, session, sort, state, store, windows_clipboard,
    windows_drag,
};
pub use platform::{elevate, fonts, icon_themes, launch, plugins, shells, updates, winpath, wsl};
pub use tools::{
    diff, disk_usage, duplicates, file_list, folder_size, git, mark_conditions, metadata, owner,
    plugin_fields, plugin_viewer, quick_compare, rename, results_check, search, sync, viewer,
};

pub use command::user_program;
pub use command::{
    Accelerator, ArgLimits, CommandId, CommandRegistry, CommandSpec, DEFAULT_DYNAMIC_CATEGORY,
    DEFAULT_DYNAMIC_ICON, DYNAMIC_PREFIXES, DynamicCommand, DynamicCommandError, DynamicCommands,
    ExpandError, InputContext, Invocation, KeyBinding, Keymap, KeymapError, ListFile, Modifiers,
    ProgramContext, RegistryError, UserProgram, is_dynamic_id,
};
pub use config::removal;
pub use config::{
    AdminCopyOwner, AppearanceConfig, ArchivesConfig, AssociationConfig, BookmarkConfig,
    CURRENT_CONFIG_VERSION, CapabilityRequirement, ColorRuleConfig, ColumnAlign, ColumnConfig,
    CommandLineOutput, CommentStorage, CommentsConfig, Config, ConfigError, ConfigFile,
    ConfigStore, CustomColumnConfig, DEFAULT_THUMBNAIL_SIZE, ExtensionDisplay, FROM_SKIN,
    FileOpsConfig, FontsConfig, GeneralConfig, InterfaceConfig, KeymapConfig, LayoutConfig,
    LegacyEncoding, NetworkConfig, NotificationMode, PanelsConfig, PlacesConfig, PluginAnswers,
    PluginPasswords, PluginSettingError, PluginSettingsConfig, PluginsConfig, RightClick, RunMode,
    SavedForPlugin, SearchConfig, Setting, SettingKind, SettingsPage, SettingsSchema, SpaceAction,
    THUMBNAIL_SIZES, TerminalColorScheme, TerminalConfig, ToolWindowsConfig, TrustedPlugin,
    UpdateChannel, UpdatesConfig, UserCommandConfig, UserCommandKind, UserCommandProblem,
    ViewModeConfig, ViewerConfig, ViewerImageScale, ViewerOpenIn, WorkingFolder, ZipNameEncoding,
    check_user_commands, is_custom_view, next_custom_view, portable, resolve_config_dir,
    resolve_state_dir, snap_thumbnail_size, step_thumbnail_size, suggest_user_command_id,
};
pub use config::{RememberedView, VIEW_MEMORY_LIMIT, ViewMemoryConfig, ViewPlace, view_key};
pub use context_menu::{ContextMenuAction, ContextMenuModel};
pub use custom_columns::{
    CUSTOM_COLUMN_PREFIX, CUSTOM_COLUMN_SAMPLES, CustomColumn, CustomColumnProblem,
    CustomColumnSample, CustomColumns, custom_column_id, custom_column_view_id,
    plugin_field_template, remove_view_column, set_view_column, suggest_custom_column_id,
    valid_custom_column_id, view_shows_column,
};
pub use disk_usage::DiskUsageConfig;
pub use entry::{Attrs, Entry, EntryKey, EntryKind, Listing};
pub use error::{CertificateNeeded, PasswordError, ReadOnlyFoldersError, VfsError};
pub use file_list::FileListConfig;
pub use folder_size::{
    FolderSize, FolderSizePool, SizeUpdate, measure_folder, size_survives_listing,
};
pub use jobs::{
    Answer, Blocked, ConflictOffers, ConflictPolicy, ErrorAction, ItemErrors, JobBatch, JobCtx,
    JobError, JobEvent, JobId, JobKind, JobManager, JobPhase, JobProgress, JobQuestion, JobState,
    LeftOutLinks, LinkAction, Locked, Operation, Outcome, Plan, ReadOnlyAction, Route, is_leftover,
};
pub use launch::{
    LaunchAction, LaunchRule, Program, ProgramKind, ProgramsConfig, RuleApplication, RuleKind,
    RunCommand,
};
pub use location::{Location, VirtualId};
pub use mark_conditions::{
    ConditionError, ConditionProblem, MarkConditions, MarkConditionsConfig, MarkKind, Tri,
};
pub use mask::Mask;
pub use metadata::{
    DisplayContext, Metadata, MetadataDateTime, MetadataError, MetadataField, MetadataGroup,
    MetadataKind, MetadataLimits, MetadataValue, ValueTone,
};
pub use name_order::{NameKey, NameOrder};
pub use names::{name_problem, propose_name, shorten_in};
pub use ops::pack_spec::{
    Encryption, FormatCaps, LevelPreset, LevelSpec, PackConfig, PackFormatPrefs, PackOptionsError,
    PackType, PackWriter, Password, PasswordIssue, check_password_fields,
};
pub use ops::{
    AddToArchive, Copy, CopyOperation, CopyOptions, Delete, DeleteFromZip, DeleteOperation,
    DeleteOptions, Link, LinkError, LinkItem, LinkKind, LinkPlanError, Mkdir, MkdirOperation, Move,
    MoveOperation, MoveOptions, Pack, PackFormat, PackOptions, PluginPack, Rename, RenameOperation,
    Restore, TargetStyle, TestArchive, Unpack, create_link, link_privilege_message, rename_sibling,
    set_local_utc_offset,
};
pub use pattern::{
    Pattern, PatternError, PatternKind, PatternsConfig, RECENT_PATTERN_LIMIT, SavedPattern,
    push_recent, push_recent_last, remove_recent,
};
pub use platform::{
    BasicPlatform, Capabilities, FreeSpace, PlatformServices, UserDirs, Volume, VolumeKind,
};
pub use policy::{
    AttributeChange, Denial, DenialCode, FsOperation, OpContext, check_file, check_file_size,
    check_name, same_name,
};
pub use property::{Properties, PropertyDescriptor, PropertyKey, PropertyType, PropertyValue};
pub use rename::{
    CompiledPipeline, DEFAULT_PRESET_NAME, ExtensionMode, MaskError, MaskPart, PipelineError,
    PresetError, RenameCase, RenameConfig, RenameCounter, RenameError, RenameItem, RenameLog,
    RenamePipeline, RenamePlan, RenamePreset, RenameRecord, RenameRollbackFailure, RenameScript,
    RenameSpec, RenameStepConfig, RenameUndoReport, SearchReplace,
};
pub use rename::{Mask as RenameMask, SearchError as RenameSearchError};
pub use search::{
    ContentQuery, MatchSnippet, ResultQueue, SearchAttrs, SearchDiagnostic, SearchDiagnosticKind,
    SearchEncoding, SearchError, SearchEvent, SearchHit, SearchKind, SearchQuery, SearchRange,
    SearchStats, Searcher, validate_content,
};
pub use session::{
    DEFAULT_SPLIT_RATIO, DialogHistories, PendingSave, Session, SessionError, SessionFilter,
    SessionLocation, SessionMark, SessionMultiRename, SessionPanel, SessionStore, SessionTab,
    SessionWindow, WindowSession, sanitize_split_ratio, split_position_of, split_ratio_of,
};
pub use sort::{SortKey, SortSpec};
pub use state::{
    AppState, ColumnDef, ColumnFit, ColumnRoom, FilterState, FreshRead, ListingCache, LoadState,
    MarkSet, NavHistory, PanelState, Side, TabId, TabLock, TabState, ViewKind, ViewModeDef,
    ViewModeId, column_fits, narrow_columns, visible_columns,
};
pub use store::{
    Effect, GIVE_UP_AFTER, MarkMatching, Msg, STILL_WAITING_AFTER, Stall, StateChange, Store,
    listing_changes, location_name, parent_location, stall, update,
};
pub use sync::{
    ApplyOutcome, CompareBy, DiffItem, DiffStatus, SyncAction, SyncOptions, SyncPlanError, SyncRun,
    SyncStep, apply_action, compare, compare_stream, default_action, plan_sync, plan_sync_with,
    recompare,
};
pub use units::{SizeFormat, format_size, format_size_iec, format_size_si};
pub use vfs::{
    BRANCH_DEPTH_LIMIT, BRANCH_ENTRY_LIMIT, BRANCH_ID_PREFIX, BranchLimits, BranchSummary,
    BranchVfs, CancelToken, CaseSensitivity, DirectoryModel, DirectorySize, DroppedRows, FsInfo,
    FsKind, FsTraits, HiddenModel, ListingDelta, LocalVfs, MemoryVfs, NameLength, NameProblem,
    NameRules, PathStyle, PermissionModel, ReadOnlyFolders, ReadOnlyReason, ReadSeek,
    RemoteSchemes, UnsupportedVfs, Vfs, VfsCaps, VfsRegistry, WriteOpts, calculate_directory_size,
    relative_path, result_path, uri_scheme,
};
