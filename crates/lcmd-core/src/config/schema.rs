use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::migrate::CURRENT_CONFIG_VERSION;
pub use lcmd_formats::{ArchivesConfig, ZipNameEncoding};

use crate::code_page::CodePage;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub general: GeneralConfig,
    /// The check for new releases (Windows).
    pub updates: UpdatesConfig,
    pub interface: InterfaceConfig,
    pub appearance: AppearanceConfig,
    pub layout: LayoutConfig,
    pub panels: PanelsConfig,
    pub view_modes: Vec<ViewModeConfig>,
    pub keymap: KeymapConfig,
    pub command_palette: CommandPaletteConfig,
    pub toolbar: Vec<String>,
    pub button_bar: Vec<String>,
    pub file_ops: FileOpsConfig,
    pub archives: ArchivesConfig,
    /// File comments (`descript.ion` or an extended attribute).
    pub comments: CommentsConfig,
    pub viewer: ViewerConfig,
    pub search: SearchConfig,
    /// Where the larger tools open (main window or a separate window).
    pub tool_windows: ToolWindowsConfig,
    pub network: NetworkConfig,
    pub places: PlacesConfig,
    pub terminal: TerminalConfig,
    pub associations: Vec<AssociationConfig>,
    /// What Enter does with executable files.
    pub programs: crate::ProgramsConfig,
    pub color_rules: Vec<ColorRuleConfig>,
    /// Columns whose cells are rendered from a template; a view mode shows one
    /// with the column id `custom:<id>`. Edited in the config file.
    pub custom_columns: Vec<CustomColumnConfig>,
    /// Commands the user defines (`[[user_commands]]`); each is the command
    /// `user.<id>`.
    pub user_commands: Vec<super::UserCommandConfig>,
    pub patterns: crate::PatternsConfig,
    /// Last used pack format and per-format options (never passwords).
    pub pack: crate::PackConfig,
    /// Saved multi-rename presets and scripts.
    pub rename: crate::RenameConfig,
    /// Last options of the disk usage dialog.
    pub disk_usage: crate::DiskUsageConfig,
    /// Last conditions of "Select by pattern" besides the name mask.
    pub mark_conditions: crate::MarkConditionsConfig,
    /// Last choices of the "Save file list" and "Copy file list" dialog.
    pub file_list: crate::FileListConfig,
    /// Last choices of the "Encode file" dialog.
    pub encode: crate::coding::EncodeConfig,
    pub view_memory: super::ViewMemoryConfig,
    /// The plugins the user has allowed (`machine.toml` only).
    pub plugins: super::PluginsConfig,
    /// The settings of plugins, by plugin id.
    #[serde(skip_serializing_if = "super::PluginSettingsConfig::is_empty")]
    pub plugin_settings: super::PluginSettingsConfig,
    /// Those that belong to this computer only (`machine.toml`).
    #[serde(skip_serializing_if = "super::PluginSettingsConfig::is_empty")]
    pub plugin_settings_here: super::PluginSettingsConfig,
    /// The passwords among them (`secrets.toml`, or a note that the keyring has one).
    #[serde(skip_serializing_if = "super::PluginPasswords::is_empty")]
    pub plugin_passwords: super::PluginPasswords,
    /// Last answers of the forms of plugins' commands (`state.toml`).
    #[serde(skip_serializing_if = "super::PluginAnswers::is_empty")]
    pub plugin_answers: super::PluginAnswers,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CURRENT_CONFIG_VERSION,
            general: GeneralConfig::default(),
            updates: UpdatesConfig::default(),
            interface: InterfaceConfig::default(),
            appearance: AppearanceConfig::default(),
            layout: LayoutConfig::default(),
            panels: PanelsConfig::default(),
            view_modes: vec![ViewModeConfig::default()],
            keymap: KeymapConfig::default(),
            command_palette: CommandPaletteConfig::default(),
            toolbar: vec![
                "back".to_owned(),
                "forward".to_owned(),
                "up".to_owned(),
                "home".to_owned(),
                "refresh".to_owned(),
                "new-tab".to_owned(),
                "view-mode".to_owned(),
                "panel.quick-search".to_owned(),
                "file.search".to_owned(),
            ],
            button_bar: [
                "help.contents",
                "file.view",
                "file.edit",
                "file.copy",
                "file.move",
                "file.mkdir",
                "file.delete",
                "show.main-menu",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            file_ops: FileOpsConfig::default(),
            archives: ArchivesConfig::default(),
            comments: CommentsConfig::default(),
            viewer: ViewerConfig::default(),
            search: SearchConfig::default(),
            tool_windows: ToolWindowsConfig::default(),
            network: NetworkConfig::default(),
            places: PlacesConfig::default(),
            terminal: TerminalConfig::default(),
            associations: Vec::new(),
            programs: crate::ProgramsConfig::default(),
            color_rules: Vec::new(),
            custom_columns: Vec::new(),
            user_commands: Vec::new(),
            patterns: crate::PatternsConfig::default(),
            pack: crate::PackConfig::default(),
            rename: crate::RenameConfig::default(),
            disk_usage: crate::DiskUsageConfig::default(),
            mark_conditions: crate::MarkConditionsConfig::default(),
            file_list: crate::FileListConfig::default(),
            encode: crate::coding::EncodeConfig::default(),
            view_memory: super::ViewMemoryConfig::default(),
            plugins: super::PluginsConfig::default(),
            plugin_settings: super::PluginSettingsConfig::default(),
            plugin_settings_here: super::PluginSettingsConfig::default(),
            plugin_passwords: super::PluginPasswords::default(),
            plugin_answers: super::PluginAnswers::default(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeymapConfig {
    pub bindings: BTreeMap<String, Vec<String>>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// Behaviour of the command palette.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandPaletteConfig {
    /// Also find commands by synonyms and, in another language, by their
    /// English names.
    pub similar_terms: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for CommandPaletteConfig {
    fn default() -> Self {
        Self {
            similar_terms: true,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileOpsConfig {
    /// Copy (F5) and Move (F6) open their box. Off: they copy or move to the
    /// folder of the other panel at once.
    pub confirm_copy: bool,
    pub confirm_move: bool,
    pub conflict_policy: String,
    pub buffer_size_kib: u32,
    pub max_parallel_jobs: u32,
    pub verify_after_copy: bool,
    /// Initial state of "Copy what symbolic links point to" in the Copy and
    /// Move dialogs, and the behaviour of copies and moves without the dialog
    /// (drag and drop, paste). Off: a link is copied as a link.
    pub follow_symlinks: bool,
    /// Copy local files with reflink / in-kernel `copy_file_range` when
    /// possible instead of the userspace read/write loop.
    pub native_copy: bool,
    /// Whom files copied or unpacked in administrator mode belong to.
    pub admin_copy_owner: AdminCopyOwner,
    /// Initial state of "Follow symbolic links" in the Synchronize dialog,
    /// updated whenever the checkbox is toggled.
    pub sync_follow_links: bool,
    /// Last choice of "Put each archive in its own folder" in the Unpack
    /// dialog.
    pub unpack_own_folder: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for FileOpsConfig {
    fn default() -> Self {
        Self {
            confirm_copy: true,
            confirm_move: true,
            conflict_policy: "ask".to_owned(),
            buffer_size_kib: 1024,
            max_parallel_jobs: 1,
            verify_after_copy: false,
            follow_symlinks: false,
            native_copy: true,
            admin_copy_owner: AdminCopyOwner::default(),
            sync_follow_links: false,
            unpack_own_folder: false,
            extra: BTreeMap::new(),
        }
    }
}

/// `file_ops.admin_copy_owner`: the owner of what a copy or an unpack makes in
/// administrator mode. Unknown values fall back to [`AdminCopyOwner::Ask`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminCopyOwner {
    /// The owner of the folder the files are copied to.
    TargetFolder,
    /// The owner of the files that are copied.
    Original,
    /// Ask once per job, when the two are not the same.
    #[default]
    #[serde(other)]
    Ask,
}

impl AdminCopyOwner {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::TargetFolder => "target_folder",
            Self::Original => "original",
        }
    }
}

/// File comments: where they are kept and how old text files are decoded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommentsConfig {
    /// Where comments are stored.
    pub storage: CommentStorage,
    /// Whether copying, moving, renaming and deleting a file carries its
    /// comment along (see [`crate::comments::CommentSync`]).
    pub keep_in_sync: bool,
    /// The code page of `descript.ion` files that are neither UTF-8 nor start
    /// with a byte order mark (written by DOS and Windows programs). See
    /// [`CommentsConfig::legacy_code_page`].
    pub legacy_encoding: LegacyEncoding,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for CommentsConfig {
    fn default() -> Self {
        Self {
            storage: CommentStorage::default(),
            keep_in_sync: true,
            legacy_encoding: LegacyEncoding::default(),
            extra: BTreeMap::new(),
        }
    }
}

impl CommentsConfig {
    /// The code page 8-bit `descript.ion` text is decoded with: the
    /// configured one, or for [`LegacyEncoding::Auto`] the Windows ("ANSI")
    /// one of the interface language ([`CodePage::ansi_for_language`]; 1252
    /// before the application set the language, as in core tests).
    #[must_use]
    pub fn legacy_code_page(&self) -> CodePage {
        self.legacy_encoding.code_page().unwrap_or_else(|| {
            crate::i18n::language().map_or(CodePage::Cp1252, CodePage::ansi_for_language)
        })
    }
}

/// `comments.storage`: a `descript.ion` file in each folder (readable by
/// Total Commander, FAR and others) or the extended attribute
/// `user.xdg.comment` of each file (Linux, local files only). Unknown values
/// fall back to [`CommentStorage::DescriptIon`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentStorage {
    Xattr,
    #[default]
    #[serde(other)]
    DescriptIon,
}

impl CommentStorage {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DescriptIon => "descript_ion",
            Self::Xattr => "xattr",
        }
    }
}

/// `comments.legacy_encoding`: `auto`, a Windows code page (`cp1250`, …) or
/// a DOS one (`cp852`, …). Unknown values fall back to
/// [`LegacyEncoding::Auto`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyEncoding {
    Cp1250,
    Cp1251,
    Cp1252,
    Cp437,
    Cp737,
    Cp775,
    Cp850,
    Cp852,
    Cp855,
    Cp857,
    Cp860,
    Cp861,
    Cp862,
    Cp863,
    Cp865,
    Cp866,
    Cp869,
    /// From the interface language. Also the fallback for unknown values.
    #[default]
    #[serde(other)]
    Auto,
}

impl LegacyEncoding {
    /// The values in the order the Preferences list shows them.
    pub const ALL: [Self; 18] = [
        Self::Auto,
        Self::Cp1250,
        Self::Cp1251,
        Self::Cp1252,
        Self::Cp437,
        Self::Cp850,
        Self::Cp852,
        Self::Cp866,
        Self::Cp855,
        Self::Cp737,
        Self::Cp869,
        Self::Cp857,
        Self::Cp775,
        Self::Cp862,
        Self::Cp860,
        Self::Cp861,
        Self::Cp863,
        Self::Cp865,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cp1250 => "cp1250",
            Self::Cp1251 => "cp1251",
            Self::Cp1252 => "cp1252",
            Self::Cp437 => "cp437",
            Self::Cp737 => "cp737",
            Self::Cp775 => "cp775",
            Self::Cp850 => "cp850",
            Self::Cp852 => "cp852",
            Self::Cp855 => "cp855",
            Self::Cp857 => "cp857",
            Self::Cp860 => "cp860",
            Self::Cp861 => "cp861",
            Self::Cp862 => "cp862",
            Self::Cp863 => "cp863",
            Self::Cp865 => "cp865",
            Self::Cp866 => "cp866",
            Self::Cp869 => "cp869",
        }
    }

    /// The fixed code page; `None` for [`Self::Auto`].
    #[must_use]
    pub fn code_page(self) -> Option<CodePage> {
        Some(match self {
            Self::Auto => return None,
            Self::Cp1250 => CodePage::Cp1250,
            Self::Cp1251 => CodePage::Cp1251,
            Self::Cp1252 => CodePage::Cp1252,
            Self::Cp437 => CodePage::Cp437,
            Self::Cp737 => CodePage::Cp737,
            Self::Cp775 => CodePage::Cp775,
            Self::Cp850 => CodePage::Cp850,
            Self::Cp852 => CodePage::Cp852,
            Self::Cp855 => CodePage::Cp855,
            Self::Cp857 => CodePage::Cp857,
            Self::Cp860 => CodePage::Cp860,
            Self::Cp861 => CodePage::Cp861,
            Self::Cp862 => CodePage::Cp862,
            Self::Cp863 => CodePage::Cp863,
            Self::Cp865 => CodePage::Cp865,
            Self::Cp866 => CodePage::Cp866,
            Self::Cp869 => CodePage::Cp869,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub connect_timeout_seconds: u32,
    /// Where new passwords of saved locations are kept.
    pub credential_storage: crate::network::CredentialStorage,
    /// Saved network locations (version 3 kept bare URIs in `bookmarks`).
    pub locations: Vec<crate::network::NetworkLocation>,
    /// SFTP through lcmd's built-in client (`lcmd-sftp`) instead of `GVfs`.
    /// Where `GVfs` does not serve SFTP (always on Windows) the built-in
    /// client is used, whatever this says (see
    /// [`NetworkConfig::sftp_builtin_active`]).
    pub sftp_builtin: bool,
    /// FTP and FTPS through lcmd's built-in client (`lcmd-ftp`) instead of
    /// `GVfs`; where `GVfs` does not serve the protocol, the built-in one is
    /// used anyway (see [`NetworkConfig::ftp_builtin_active`]).
    pub ftp_builtin: bool,
    /// Whether "Add the key to the SSH agent" is ticked in the passphrase
    /// box: the last answer given there.
    pub add_key_to_agent: bool,
    /// How long the agent keeps a key added from that box: `agent` (as long
    /// as it keeps keys), `1h`, `8h` or `1d`.
    pub agent_key_lifetime: String,
    /// Whether the agent asks before each use of such a key.
    pub agent_key_confirm: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl NetworkConfig {
    /// [`Self::agent_key_lifetime`], with a value this version does not know
    /// taken as the shortest one: a key must not stay longer than was meant.
    #[must_use]
    pub fn key_lifetime(&self) -> &str {
        match self.agent_key_lifetime.as_str() {
            known @ ("agent" | "1h" | "8h" | "1d") => known,
            _ => "1h",
        }
    }

    /// Whether SFTP goes through the built-in client: when [`Self::sftp_builtin`]
    /// is set, and always where it is the only one, which is on Windows and
    /// where `GVfs` does not serve SFTP (`gvfs`).
    #[must_use]
    pub fn sftp_builtin_active(&self, gvfs: bool) -> bool {
        cfg!(windows) || !gvfs || self.sftp_builtin
    }

    /// Whether the FTP or FTPS scheme that `GVfs` serves or not (`gvfs`) goes
    /// through the built-in client, as [`Self::sftp_builtin_active`].
    #[must_use]
    pub fn ftp_builtin_active(&self, gvfs: bool) -> bool {
        cfg!(windows) || !gvfs || self.ftp_builtin
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            connect_timeout_seconds: 30,
            credential_storage: crate::network::CredentialStorage::default(),
            locations: Vec::new(),
            sftp_builtin: false,
            ftp_builtin: false,
            add_key_to_agent: false,
            agent_key_lifetime: "agent".to_owned(),
            agent_key_confirm: false,
            extra: BTreeMap::new(),
        }
    }
}

/// A user bookmark shown in the Places menu: a local path or a remote URI
/// with an optional label (the location's name is shown when it is empty).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BookmarkConfig {
    pub location: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlacesConfig {
    pub bookmarks: Vec<BookmarkConfig>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub command: String,
    pub arguments: Vec<String>,
    pub follow_active_directory: bool,
    pub height: u32,
    pub shell: String,
    pub external_command: String,
    /// Leave keyboard focus in the command line after it runs a command
    /// instead of returning it to the active panel (default).
    pub keep_command_line_focus: bool,
    /// When the terminal panel is shown after a command from the command
    /// line finishes.
    pub command_line_output: CommandLineOutput,
    /// Colours of the embedded terminal: follow the app's light or dark
    /// style (default), or always dark or light.
    pub color_scheme: TerminalColorScheme,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// `terminal.command_line_output`: whether the terminal panel is shown when a
/// command run from the command line finishes. Unknown values in the file
/// fall back to [`CommandLineOutput::OnError`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandLineOutput {
    /// Leave the terminal hidden.
    Never,
    /// Show it after every command.
    Always,
    /// Show it when the command failed (non-zero exit status). Also the
    /// fallback for unknown values.
    #[default]
    #[serde(other)]
    OnError,
}

impl CommandLineOutput {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::OnError => "on_error",
            Self::Always => "always",
        }
    }

    /// Whether the output is shown after a command that ended with `status`
    /// (`None`: not known, as in a shell without integration).
    #[must_use]
    pub fn shows(self, status: Option<i32>) -> bool {
        match self {
            Self::Never => false,
            Self::OnError => status.is_some_and(|status| status != 0),
            Self::Always => true,
        }
    }
}

/// `terminal.color_scheme`. Unknown values in the file fall back to
/// [`TerminalColorScheme::Follow`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalColorScheme {
    /// Always the dark palette and background.
    Dark,
    /// Always the light palette and background.
    Light,
    /// Dark in a dark app, light in a light one. Also the fallback for
    /// unknown values.
    #[default]
    #[serde(other)]
    Follow,
}

impl TerminalColorScheme {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Follow => "follow",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Whether the terminal is dark when the app style is `app_dark`.
    #[must_use]
    pub fn is_dark(self, app_dark: bool) -> bool {
        match self {
            Self::Follow => app_dark,
            Self::Dark => true,
            Self::Light => false,
        }
    }
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            arguments: Vec::new(),
            follow_active_directory: true,
            height: 240,
            shell: String::new(),
            external_command: String::new(),
            keep_command_line_focus: false,
            command_line_output: CommandLineOutput::OnError,
            color_scheme: TerminalColorScheme::Follow,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssociationConfig {
    #[serde(alias = "extension")]
    pub mask: String,
    pub command: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorRuleConfig {
    pub mask: String,
    pub css_class: String,
}

/// Text alignment of a custom column.
/// Unknown values in the file fall back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnAlign {
    /// Right-aligned, for numbers.
    End,
    /// Left-aligned (right-aligned in right-to-left languages). Also the fallback
    /// for unknown values.
    #[default]
    #[serde(other)]
    Start,
}

/// A user-defined column (`[[custom_columns]]`). Its cells are the rendering of
/// `template` (text with `{ expression }` placeholders, see docs/SCRIPTING.md).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomColumnConfig {
    /// Unique; a view mode refers to the column as `custom:<id>`.
    pub id: String,
    /// Header text; the id when empty.
    pub title: String,
    pub template: String,
    pub align: ColumnAlign,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// How the Full view shows file extensions (`general.extension_display`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionDisplay {
    /// The Name column shows the whole name; the Ext column is hidden.
    #[default]
    InName,
    /// The Name column shows the name without extension; Ext shows it (when
    /// the view mode shows the Ext column).
    Separate,
}

impl ExtensionDisplay {
    pub fn is_separate(self) -> bool {
        self == Self::Separate
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InName => "in_name",
            Self::Separate => "separate",
        }
    }
}

/// What the Space key does on the item under the cursor (`general.space_action`).
/// Unknown values in the file fall back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceAction {
    /// Only start computing a folder's size; never touch marks.
    SizeOnly,
    /// Toggle the mark and, on a folder, start computing its size. Also the
    /// fallback for unknown values.
    #[default]
    #[serde(other)]
    MarkAndSize,
}

impl SpaceAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MarkAndSize => "mark_and_size",
            Self::SizeOnly => "size_only",
        }
    }
}

/// What a right click on a file or on the empty space of a panel opens, on
/// Windows (`general.right_click`). Unknown values in the file fall back to the
/// default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RightClick {
    /// lcmd's menu.
    Lcmd,
    /// The menu of the system.
    System,
    /// lcmd's menu with an entry that opens the menu of the system. Also the
    /// fallback for unknown values.
    #[default]
    #[serde(other)]
    LcmdWithSystem,
}

impl RightClick {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LcmdWithSystem => "lcmd_with_system",
            Self::Lcmd => "lcmd",
            Self::System => "system",
        }
    }

    /// Whether a right click opens the menu of the system. With Shift it is
    /// always lcmd's, and so it is for what the system has no menu for.
    #[must_use]
    pub fn opens_system_menu(self, shift: bool, available: bool) -> bool {
        self == Self::System && available && !shift
    }

    /// Whether lcmd's menu has the entry that opens the menu of the system.
    #[must_use]
    pub fn has_entry(self, available: bool) -> bool {
        self != Self::Lcmd && available
    }
}

/// Which releases the update check offers (`updates.channel`).
/// Unknown values in the file fall back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateChannel {
    Stable,
    /// Prereleases too.
    Preview,
    /// The user has not chosen: see [`UpdatesConfig::channel_for`].
    #[default]
    #[serde(other)]
    Unset,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Preview => "preview",
            Self::Unset => "unset",
        }
    }
}

/// The check for new releases.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    pub check_automatically: bool,
    pub channel: UpdateChannel,
    /// When the last check was made, in seconds since 1970; 0: never
    /// (remembered, not a setting).
    pub last_check: u64,
    /// The newest version the user has been told of (remembered).
    pub announced: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl UpdatesConfig {
    /// The channel in effect in the program of version `current`: what the
    /// user chose, else stable, and preview for a build that is a preview.
    #[must_use]
    pub fn channel_for(&self, current: &str) -> UpdateChannel {
        match self.channel {
            UpdateChannel::Unset
                if crate::updates::Version::parse(current)
                    .is_some_and(|version| version.is_prerelease()) =>
            {
                UpdateChannel::Preview
            }
            UpdateChannel::Unset => UpdateChannel::Stable,
            chosen => chosen,
        }
    }
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            check_automatically: true,
            channel: UpdateChannel::Unset,
            last_check: 0,
            announced: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// How the application reports results and errors (`general.notifications`).
/// Unknown values in the file fall back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationMode {
    /// Desktop notifications from the system's notification service; the
    /// application falls back to toasts where it has none.
    System,
    /// Toasts inside the window. Also the fallback for unknown values.
    #[default]
    #[serde(other)]
    InApp,
}

impl NotificationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InApp => "in-app",
            Self::System => "system",
        }
    }
}

/// Where the F3 viewer opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerOpenIn {
    /// Inside the main window, replacing the panels area.
    #[default]
    WindowOverlay,
    /// In its own top-level window.
    SeparateWindow,
}

impl ViewerOpenIn {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowOverlay => "window_overlay",
            Self::SeparateWindow => "separate_window",
        }
    }
}

/// How the viewer and the quick view show an image first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerImageScale {
    /// At its own size (1:1), scrolling when it is larger than the window.
    Original,
    /// Shrunk to fit the window (never enlarged beyond 100%). Also the
    /// fallback for unknown values.
    #[default]
    #[serde(other)]
    Fit,
}

impl ViewerImageScale {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fit => "fit",
            Self::Original => "original",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewerConfig {
    pub open_in: ViewerOpenIn,
    /// Wrap long lines in the text view (off: scroll sideways).
    pub wrap_lines: bool,
    /// How an image is shown when it opens: fitted to the window or 1:1.
    pub image_scale: ViewerImageScale,
    /// Colour the text of known formats (TOML, JSON, YAML, diff, logs, ...).
    pub highlight_syntax: bool,
    /// Files larger than this many MiB are shown without colours, so large
    /// logs stay fast.
    pub highlight_limit_mib: u32,
    /// Use the view last chosen by hand for files of the same type.
    pub remember_view: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self {
            open_in: ViewerOpenIn::default(),
            wrap_lines: false,
            image_scale: ViewerImageScale::default(),
            highlight_syntax: true,
            highlight_limit_mib: 32,
            remember_view: true,
            extra: BTreeMap::new(),
        }
    }
}

impl ViewerConfig {
    /// The size limit of highlighting in bytes.
    #[must_use]
    pub fn highlight_limit_bytes(&self) -> u64 {
        u64::from(self.highlight_limit_mib) * 1024 * 1024
    }
}

/// The Alt+F7 search window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// Where the search opens (same choices as the viewer).
    pub open_in: ViewerOpenIn,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// Where the tools without their own section open. The viewer and the search
/// keep their own `open_in` keys (`[viewer]`, `[search]`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolWindowsConfig {
    pub preferences: ViewerOpenIn,
    pub multi_rename: ViewerOpenIn,
    pub sync: ViewerOpenIn,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// The language of the interface.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceConfig {
    /// `system` follows the operating system's language; otherwise a language
    /// code of an available translation (`pl`, `pt_BR`, ...) or `en`. A code
    /// without a translation behaves like `system`. Read once at startup.
    pub language: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl InterfaceConfig {
    /// The value of [`Self::language`] that follows the system language.
    pub const SYSTEM_LANGUAGE: &'static str = "system";
}

impl Default for InterfaceConfig {
    fn default() -> Self {
        Self {
            language: Self::SYSTEM_LANGUAGE.to_owned(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub editor_cmd: String,
    pub confirm_delete: bool,
    pub use_trash: bool,
    pub show_hidden: bool,
    pub show_parent_entry: bool,
    /// How byte sizes are shown (`iec` and `si` are read as the automatic formats).
    pub size_units: crate::units::SizeFormat,
    pub date_format: String,
    /// Where the file extension is shown in the Full view.
    pub extension_display: ExtensionDisplay,
    pub quick_filter_mode: crate::state::tab::QuickFilterMode,
    /// Space marks the item under the cursor and moves to the next one
    /// (Insert always does). When off, Space leaves the cursor in place.
    pub space_moves_cursor: bool,
    /// What Space does: mark (and size folders) or only size folders.
    pub space_action: SpaceAction,
    /// What a right click opens (Windows only).
    pub right_click: RightClick,
    /// Where results and errors are reported: toasts in the window or
    /// desktop (system) notifications.
    pub notifications: NotificationMode,
    /// Claim `org.freedesktop.FileManager1` on the session bus so other
    /// applications can reveal files here ("Show in folder"). Config file only.
    pub own_file_manager_dbus: bool,
    /// The next start restores every main window that was open when the
    /// application quit; off restores only the window that was closed last.
    /// Read once at startup.
    pub restore_all_windows: bool,
    /// Mount a removable drive (USB stick, card) when it is plugged in, like
    /// the file managers of GNOME and KDE do. Off by default: on a desktop
    /// where something else mounts drives, doing it twice is pointless, and
    /// the drive is listed in Places as "Not mounted" either way.
    pub automount_removable: bool,
    /// Windows: use the system input method (IME) for text entry. Off avoids
    /// crashes seen in GTK's Windows IME support, at the price of input
    /// methods for Chinese, Japanese, Korean and similar (dead keys and
    /// `AltGr` of the keyboard layout still work). Read once at startup;
    /// `--no-native-input` and `LCMD_NATIVE_INPUT=0` override it for a run.
    pub native_input: bool,
    /// Keep a diagnostic log (see `lcmd_core::diagnostics`). Off by default;
    /// `--diagnostics` and `LCMD_DIAGNOSTICS=1` turn it on for a run.
    pub diagnostic_log: bool,
    /// The quick tour has been shown (remembered, not a setting).
    pub tour_shown: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            editor_cmd: String::new(),
            confirm_delete: true,
            use_trash: true,
            show_hidden: false,
            show_parent_entry: true,
            size_units: crate::units::SizeFormat::default(),
            date_format: "%Y-%m-%d %H:%M".to_owned(),
            extension_display: ExtensionDisplay::default(),
            quick_filter_mode: crate::state::tab::QuickFilterMode::default(),
            space_moves_cursor: true,
            space_action: SpaceAction::default(),
            right_click: RightClick::default(),
            notifications: NotificationMode::default(),
            own_file_manager_dbus: true,
            restore_all_windows: false,
            automount_removable: false,
            native_input: true,
            diagnostic_log: false,
            tour_shown: false,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    /// The skin: `desktop` (follow the desktop), `adwaita`, a built-in skin or
    /// the folder name of one in `skins/`.
    pub skin: String,
    /// Colour scheme: `system`, `light`, `dark` or [`FROM_SKIN`].
    pub theme: String,
    pub row_density: String,
    /// Spacing of the whole interface: `regular`, `compact` or [`FROM_SKIN`].
    pub layout_density: String,
    pub icon_size: u32,
    /// Edge of a thumbnail in the Thumbnails view, in pixels: one of
    /// [`THUMBNAIL_SIZES`]. Other values are read as the nearest step
    /// ([`snap_thumbnail_size`]).
    pub thumbnail_size: u32,
    pub mark_color: String,
    /// Icon theme of file and folder icons: empty follows the system icon
    /// theme, otherwise the folder name of an installed theme.
    pub file_icon_theme: String,
    /// Windows: show the icons of Windows Explorer for files and folders
    /// instead of the icon theme's. Ignored on other platforms.
    pub windows_file_icons: bool,
    /// Icon theme of the interface (toolbar, menus, buttons): empty follows
    /// the system, otherwise the folder name of an installed theme.
    pub interface_icon_theme: String,
    /// Accent colour: `system` or one of the libadwaita accent names
    /// ([`ACCENT_COLORS`]).
    pub accent_color: String,
    pub show_toolbar: bool,
    pub show_button_bar: bool,
    pub show_command_line: bool,
    pub show_status_bars: bool,
    pub show_tab_bars: String,
    /// Draw the cursor row only in the active panel (marks stay visible).
    pub hide_inactive_cursor: bool,
    pub fonts: FontsConfig,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// The sizes of a thumbnail in the Thumbnails view (pixels, ascending).
pub const THUMBNAIL_SIZES: [u32; 9] = [48, 64, 96, 128, 160, 192, 256, 384, 512];

/// The default thumbnail size, the freedesktop "normal" thumbnail.
pub const DEFAULT_THUMBNAIL_SIZE: u32 = 128;

/// The step of [`THUMBNAIL_SIZES`] nearest to `size` (the smaller one on a tie);
/// 0 is not a size and gives [`DEFAULT_THUMBNAIL_SIZE`].
#[must_use]
pub fn snap_thumbnail_size(size: u32) -> u32 {
    if size == 0 {
        return DEFAULT_THUMBNAIL_SIZE;
    }
    THUMBNAIL_SIZES
        .into_iter()
        .min_by_key(|step| step.abs_diff(size))
        .unwrap_or(DEFAULT_THUMBNAIL_SIZE)
}

/// The step after (`larger`) or before `size` in [`THUMBNAIL_SIZES`], `None` at
/// the end of the list. `size` is snapped first.
#[must_use]
pub fn step_thumbnail_size(size: u32, larger: bool) -> Option<u32> {
    let size = snap_thumbnail_size(size);
    let index = THUMBNAIL_SIZES.iter().position(|step| *step == size)?;
    if larger {
        THUMBNAIL_SIZES.get(index + 1).copied()
    } else {
        index
            .checked_sub(1)
            .and_then(|index| THUMBNAIL_SIZES.get(index))
            .copied()
    }
}

impl AppearanceConfig {
    /// The thumbnail size to use: [`Self::thumbnail_size`] snapped to a step.
    #[must_use]
    pub fn thumbnail_size(&self) -> u32 {
        snap_thumbnail_size(self.thumbnail_size)
    }
}

/// The value of an appearance setting that takes the skin's value (or the
/// app's default when the skin has none). It is the default of `theme`,
/// `accent_color`, `mark_color`, `layout_density` and both icon themes; a
/// font says it with an empty family.
pub const FROM_SKIN: &str = "skin";

/// The accent colours of libadwaita (`AdwAccentColor`), besides `system`.
pub const ACCENT_COLORS: [&str; 9] = [
    "blue", "teal", "green", "yellow", "orange", "red", "pink", "purple", "slate",
];

/// Fonts of the interface parts that can be customised; an empty family
/// follows the system font.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontsConfig {
    /// Panels in every view mode (Full, Brief, Thumbnails, Branch).
    pub file_list: crate::fonts::FontSpec,
    /// Text and hex views of the viewer (default: system monospace).
    pub viewer: crate::fonts::FontSpec,
    /// Terminal and command line (default: system monospace).
    pub terminal: crate::fonts::FontSpec,
    /// Path bar and status bar.
    pub interface: crate::fonts::FontSpec,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            skin: "desktop".to_owned(),
            theme: FROM_SKIN.to_owned(),
            row_density: "comfortable".to_owned(),
            layout_density: FROM_SKIN.to_owned(),
            icon_size: 24,
            thumbnail_size: DEFAULT_THUMBNAIL_SIZE,
            mark_color: FROM_SKIN.to_owned(),
            file_icon_theme: FROM_SKIN.to_owned(),
            windows_file_icons: true,
            interface_icon_theme: FROM_SKIN.to_owned(),
            accent_color: FROM_SKIN.to_owned(),
            show_toolbar: true,
            show_button_bar: true,
            show_command_line: false,
            show_status_bars: true,
            show_tab_bars: "auto".to_owned(),
            hide_inactive_cursor: true,
            fonts: FontsConfig::default(),
            extra: BTreeMap::new(),
        }
    }
}

/// What the panels show about their folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelsConfig {
    /// Show the Git status of the entries and the branch in the status bar of a
    /// panel that shows a folder of a Git working tree ([`crate::git`]).
    pub git_status: bool,
    /// Sorting names does not tell upper and lower case apart
    /// ([`crate::name_order`]).
    pub sort_ignore_case: bool,
    /// Sort names by the rules of the user's language (the `LC_COLLATE` locale,
    /// the regional format on Windows).
    pub sort_by_language: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for PanelsConfig {
    fn default() -> Self {
        Self {
            git_status: true,
            sort_ignore_case: true,
            sort_by_language: true,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub orientation: String,
    pub panel_ratio: f64,
    /// Which panels are shown: `both`, `left` or `right` (only that one).
    pub visible_panels: String,
    /// Show only the active panel while the window is narrower than
    /// `auto_single_panel_width`; the saved `visible_panels` is not changed.
    pub auto_single_panel: bool,
    /// Window width in logical pixels below which `auto_single_panel` applies.
    pub auto_single_panel_width: u32,
    /// Legacy "hide the inactive panel" flag. It is read once and converted
    /// to `visible_panels` by [`LayoutConfig::migrate_single_panel`]; it is
    /// never written back when false.
    #[serde(skip_serializing_if = "is_false")]
    pub single_panel: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            orientation: "auto".to_owned(),
            panel_ratio: 0.5,
            visible_panels: "both".to_owned(),
            auto_single_panel: false,
            auto_single_panel_width: 1000,
            single_panel: false,
            extra: BTreeMap::new(),
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

impl LayoutConfig {
    /// Convert the legacy single-panel flag: the old mode showed the active
    /// panel, so it becomes "only left" or "only right" accordingly. Returns
    /// true when the configuration changed. Unknown `visible_panels` values
    /// are reset to `both`.
    pub fn migrate_single_panel(&mut self, active: crate::Side) -> bool {
        let mut changed = false;
        if self.single_panel {
            self.single_panel = false;
            changed = true;
            if self.visible_panels == "both" {
                match active {
                    crate::Side::Left => "left",
                    crate::Side::Right => "right",
                }
                .clone_into(&mut self.visible_panels);
            }
        }
        if !matches!(self.visible_panels.as_str(), "both" | "left" | "right") {
            "both".clone_into(&mut self.visible_panels);
            changed = true;
        }
        changed
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewModeConfig {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub columns: Vec<ColumnConfig>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for ViewModeConfig {
    fn default() -> Self {
        Self {
            id: "full".to_owned(),
            name: "Full".to_owned(),
            kind: "columns".to_owned(),
            columns: crate::optional_columns::USUAL_COLUMNS
                .into_iter()
                .map(|id| ColumnConfig {
                    id: id.to_owned(),
                    ..ColumnConfig::default()
                })
                .collect(),
            extra: BTreeMap::new(),
        }
    }
}

/// The ids of the view modes that are part of lcmd. Every other id is a custom
/// view, which the user can rename and remove.
pub const BUILTIN_VIEW_MODES: &[&str] = &["full", "brief", "thumbnails", "miller"];

/// Whether `id` names a custom view mode rather than a built-in one.
#[must_use]
pub fn is_custom_view(id: &str) -> bool {
    !BUILTIN_VIEW_MODES.contains(&id)
}

/// The custom view that follows `current`: the first one, or, while a custom
/// view is shown, the one after it (and the first again after the last).
#[must_use]
pub fn next_custom_view<'a>(modes: &'a [ViewModeConfig], current: &str) -> Option<&'a str> {
    let custom: Vec<&str> = modes
        .iter()
        .map(|mode| mode.id.as_str())
        .filter(|id| is_custom_view(id))
        .collect();
    let next = custom
        .iter()
        .position(|id| *id == current)
        .map_or(0, |index| (index + 1) % custom.len());
    custom.get(next).copied()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnConfig {
    pub id: String,
    pub width: u32,
    pub visible: bool,
    /// The column is shown only while its panel is at least this many logical
    /// pixels wide; 0 never hides it. Ignored for the Name column (see
    /// [`crate::column_fits`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub hide_below: u32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// Keeps a setting at its default of 0 out of the file.
#[allow(clippy::trivially_copy_pass_by_ref)] // the signature serde wants
fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Default for ColumnConfig {
    fn default() -> Self {
        Self {
            id: "name".to_owned(),
            width: 0,
            visible: true,
            hide_below: 0,
            extra: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::{ViewModeConfig, next_custom_view};

    #[test]
    fn the_custom_view_command_cycles_through_the_custom_views() {
        let modes: Vec<_> = ["full", "one", "brief", "two"]
            .into_iter()
            .map(|id| ViewModeConfig {
                id: id.to_owned(),
                ..ViewModeConfig::default()
            })
            .collect();
        for (current, expected) in [
            ("full", "one"),
            ("brief", "one"),
            ("one", "two"),
            ("two", "one"),
            ("removed", "one"),
        ] {
            assert_eq!(
                next_custom_view(&modes, current),
                Some(expected),
                "{current}"
            );
        }
        assert_eq!(next_custom_view(&modes[..1], "full"), None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn theming_settings_default_to_the_skin_and_round_trip() {
        let defaults = super::AppearanceConfig::default();
        assert_eq!(defaults.skin, "desktop");
        assert_eq!(defaults.file_icon_theme, "skin");
        assert_eq!(defaults.interface_icon_theme, "skin");
        assert_eq!(defaults.accent_color, "skin");
        let config: Config = toml::from_str(
            "[appearance]\nfile_icon_theme = \"Papirus\"\ninterface_icon_theme = \"Adwaita\"\naccent_color = \"teal\"\n",
        )
        .unwrap();
        assert_eq!(config.appearance.file_icon_theme, "Papirus");
        let text = toml::to_string(&config).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.appearance.interface_icon_theme, "Adwaita");
        assert_eq!(back.appearance.accent_color, "teal");
        assert!(super::ACCENT_COLORS.contains(&"teal"));
    }

    use super::{Config, DEFAULT_THUMBNAIL_SIZE, THUMBNAIL_SIZES, step_thumbnail_size};

    #[test]
    fn command_surface_defaults_preserve_explicit_configured_lists() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults, Config::default());
        assert_eq!(
            defaults.button_bar,
            [
                "help.contents",
                "file.view",
                "file.edit",
                "file.copy",
                "file.move",
                "file.mkdir",
                "file.delete",
                "show.main-menu"
            ]
        );
        assert_eq!(defaults.network.locations.len(), 0);
        let configured: Config =
            toml::from_str("toolbar = []\nbutton_bar = [\"file.copy\"]\n").unwrap();
        assert_eq!(configured.toolbar, [] as [String; 0]);
        assert_eq!(configured.button_bar, ["file.copy"]);
        let round_trip: Config = toml::from_str(&toml::to_string(&configured).unwrap()).unwrap();
        assert_eq!(round_trip.toolbar, configured.toolbar);
        assert_eq!(round_trip.button_bar, configured.button_bar);
    }

    #[test]
    fn git_status_is_on_by_default_and_round_trips() {
        assert!(Config::default().panels.git_status);
        let missing: Config = toml::from_str("").unwrap();
        assert!(missing.panels.git_status);
        let off: Config = toml::from_str("[panels]\ngit_status = false\nfuture = 1\n").unwrap();
        assert!(!off.panels.git_status);
        let text = toml::to_string(&off).unwrap();
        assert!(text.contains("git_status = false"), "{text}");
        assert!(text.contains("future = 1"), "unknown keys are kept: {text}");
        let round_trip: Config = toml::from_str(&text).unwrap();
        assert_eq!(round_trip.panels, off.panels);
    }

    #[test]
    fn an_unknown_key_lifetime_counts_as_the_shortest() {
        let config: Config = toml::from_str("[network]\nagent_key_lifetime = \"2w\"").unwrap();
        assert_eq!(config.network.key_lifetime(), "1h");
        assert_eq!(Config::default().network.key_lifetime(), "agent");
    }

    #[test]
    fn the_answer_about_the_ssh_agent_is_off_at_first_and_round_trips() {
        let new = Config::default().network;
        assert!(!new.add_key_to_agent && !new.agent_key_confirm);
        assert_eq!(new.agent_key_lifetime, "agent");
        let set: Config = toml::from_str(
            "[network]\nadd_key_to_agent = true\nagent_key_lifetime = \"8h\"\n\
             agent_key_confirm = true\n",
        )
        .unwrap();
        let again: Config = toml::from_str(&toml::to_string(&set).unwrap()).unwrap();
        assert_eq!(again.network, set.network);
        assert!(again.network.add_key_to_agent && again.network.agent_key_confirm);
        assert_eq!(again.network.agent_key_lifetime, "8h");
    }

    #[test]
    fn the_builtin_sftp_client_is_off_by_default_except_on_windows_and_round_trips() {
        assert!(!Config::default().network.sftp_builtin);
        assert_eq!(
            Config::default().network.sftp_builtin_active(true),
            cfg!(windows)
        );
        // Without GVfs it is the only client, switched on or not.
        assert!(Config::default().network.sftp_builtin_active(false));
        let on: Config = toml::from_str("[network]\nsftp_builtin = true\n").unwrap();
        assert!(on.network.sftp_builtin_active(true));
        let text = toml::to_string(&on).unwrap();
        assert!(text.contains("sftp_builtin = true"), "{text}");
        let round_trip: Config = toml::from_str(&text).unwrap();
        assert!(round_trip.network.sftp_builtin);
    }

    #[test]
    fn the_builtin_ftp_client_is_off_by_default_except_on_windows_and_round_trips() {
        assert!(!Config::default().network.ftp_builtin);
        assert_eq!(
            Config::default().network.ftp_builtin_active(true),
            cfg!(windows)
        );
        // Without GVfs it is the only client, switched on or not.
        assert!(Config::default().network.ftp_builtin_active(false));
        let on: Config = toml::from_str("[network]\nftp_builtin = true\n").unwrap();
        assert!(on.network.ftp_builtin_active(true));
        let text = toml::to_string(&on).unwrap();
        assert!(text.contains("ftp_builtin = true"), "{text}");
        let round_trip: Config = toml::from_str(&text).unwrap();
        assert!(round_trip.network.ftp_builtin);
    }

    #[test]
    fn palette_similar_terms_are_on_by_default_and_round_trip() {
        assert!(Config::default().command_palette.similar_terms);
        let missing: Config = toml::from_str("").unwrap();
        assert!(missing.command_palette.similar_terms);
        let off: Config = toml::from_str("[command_palette]\nsimilar_terms = false\n").unwrap();
        assert!(!off.command_palette.similar_terms);
        let text = toml::to_string(&off).unwrap();
        assert!(text.contains("similar_terms = false"), "{text}");
        let round_trip: Config = toml::from_str(&text).unwrap();
        assert_eq!(round_trip.command_palette, off.command_palette);
    }

    #[test]
    fn interface_language_defaults_to_the_system_and_round_trips() {
        assert_eq!(Config::default().interface.language, "system");
        let configured: Config =
            toml::from_str("[interface]\nlanguage = \"pl\"\nfuture = 1\n").unwrap();
        assert_eq!(configured.interface.language, "pl");
        let text = toml::to_string(&configured).unwrap();
        assert!(text.contains("language = \"pl\""), "{text}");
        assert!(text.contains("future = 1"), "unknown keys are kept: {text}");
        let round_trip: Config = toml::from_str(&text).unwrap();
        assert_eq!(round_trip.interface, configured.interface);
        // A missing or empty section falls back to the system language.
        let missing: Config = toml::from_str("").unwrap();
        assert_eq!(missing.interface.language, "system");
    }

    #[test]
    fn network_locations_and_credential_storage_round_trip() {
        use crate::network::{CredentialMode, CredentialStorage, NetworkLocation};
        let defaults = Config::default();
        assert_eq!(
            defaults.network.credential_storage,
            CredentialStorage::Automatic
        );
        let mut configured = Config::default();
        configured.network.credential_storage = CredentialStorage::Encrypted;
        let mut location = NetworkLocation::new("Office", "sftp://office.example/").unwrap();
        location.username = Some("me".to_owned());
        location.credential = CredentialMode::Anonymous;
        configured.network.locations = vec![location];
        let text = toml::to_string_pretty(&configured).unwrap();
        assert!(text.contains("[[network.locations]]"), "{text}");
        assert!(
            text.contains("credential_storage = \"encrypted\""),
            "{text}"
        );
        let round_trip: Config = toml::from_str(&text).unwrap();
        assert_eq!(round_trip.network, configured.network);
        let loose: Config = toml::from_str("[network]\ncredential_storage = \"cloud\"\n").unwrap();
        assert_eq!(
            loose.network.credential_storage,
            CredentialStorage::Automatic
        );
    }

    #[test]
    fn places_bookmarks_default_empty_and_round_trip() {
        use super::{BookmarkConfig, PlacesConfig};
        use std::collections::BTreeMap;
        assert_eq!(Config::default().places, PlacesConfig::default());
        let configured = Config {
            places: PlacesConfig {
                bookmarks: vec![
                    BookmarkConfig {
                        location: "/srv/data".to_owned(),
                        label: "Data".to_owned(),
                    },
                    BookmarkConfig {
                        location: "sftp://host/share".to_owned(),
                        label: String::new(),
                    },
                ],
                extra: BTreeMap::new(),
            },
            ..Config::default()
        };
        let text = toml::to_string(&configured).unwrap();
        let round_trip: Config = toml::from_str(&text).unwrap();
        assert_eq!(round_trip.places, configured.places);
        // A missing label or unknown keys do not break loading.
        let loose: Config =
            toml::from_str("[places]\nfuture = 1\n[[places.bookmarks]]\nlocation = \"/tmp\"\n")
                .unwrap();
        assert_eq!(loose.places.bookmarks[0].label, "");
        assert!(loose.places.extra.contains_key("future"));
    }

    #[test]
    fn terminal_defaults_and_legacy_settings_round_trip() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.terminal, super::TerminalConfig::default());
        assert!(defaults.terminal.follow_active_directory);
        assert_eq!(defaults.terminal.height, 240);
        assert_eq!(defaults.terminal.shell, "");
        assert_eq!(defaults.terminal.external_command, "");

        let mut legacy: Config = toml::from_str(
            "[terminal]\ncommand = 'legacy-terminal'\narguments = ['--hold']\ncustom = 'kept'\n",
        )
        .unwrap();
        assert_eq!(legacy.terminal.command, "legacy-terminal");
        assert_eq!(legacy.terminal.arguments, ["--hold"]);
        assert!(legacy.terminal.follow_active_directory);
        assert_eq!(legacy.terminal.height, 240);
        assert_eq!(legacy.terminal.shell, "");
        assert_eq!(legacy.terminal.external_command, "");

        legacy.terminal.follow_active_directory = false;
        legacy.terminal.height = 360;
        legacy.terminal.shell = "/bin/zsh".to_owned();
        legacy.terminal.external_command = "external-terminal".to_owned();
        let round_trip: Config = toml::from_str(&toml::to_string(&legacy).unwrap()).unwrap();
        assert_eq!(round_trip.terminal, legacy.terminal);
        assert_eq!(
            round_trip.terminal.extra.get("custom"),
            Some(&toml::Value::String("kept".to_owned()))
        );
    }

    #[test]
    fn confirm_open_defaults_on_reads_old_files_and_round_trips() {
        assert!(Config::default().archives.confirm_open);
        let old: Config = toml::from_str("[archives]\nenabled = true").unwrap();
        assert!(old.archives.confirm_open);
        let off: Config = toml::from_str("[archives]\nconfirm_open = false").unwrap();
        assert!(!off.archives.confirm_open);
        let text = toml::to_string(&off).unwrap();
        assert!(text.contains("confirm_open = false"), "{text}");
        assert!(
            !toml::from_str::<Config>(&text)
                .unwrap()
                .archives
                .confirm_open
        );
    }

    #[test]
    fn zip_name_encoding_defaults_to_auto_and_round_trips() {
        use super::ZipNameEncoding;
        use crate::code_page::CodePage;
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.archives.zip_name_encoding, ZipNameEncoding::Auto);
        for (text, expected, page) in [
            ("auto", ZipNameEncoding::Auto, None),
            ("cp437", ZipNameEncoding::Cp437, Some(CodePage::Cp437)),
            ("cp852", ZipNameEncoding::Cp852, Some(CodePage::Cp852)),
            ("cp866", ZipNameEncoding::Cp866, Some(CodePage::Cp866)),
            ("cp850", ZipNameEncoding::Cp850, Some(CodePage::Cp850)),
            ("koi8", ZipNameEncoding::Auto, None),
        ] {
            let parsed: Config =
                toml::from_str(&format!("[archives]\nzip_name_encoding = \"{text}\"\n")).unwrap();
            assert_eq!(parsed.archives.zip_name_encoding, expected, "{text}");
            assert_eq!(expected.code_page(), page, "{text}");
            assert!(parsed.archives.extra.is_empty());
        }
        let mut configured = Config::default();
        configured.archives.zip_name_encoding = ZipNameEncoding::Cp852;
        assert_eq!(configured.archives.zip_code_page(), CodePage::Cp852);
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("zip_name_encoding = \"cp852\""));
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(round_trip.archives, configured.archives);
        // Every value is written as it is read.
        for page in CodePage::ALL {
            let text = format!("cp{}", page.number());
            let parsed: Config =
                toml::from_str(&format!("[archives]\nzip_name_encoding = \"{text}\"\n")).unwrap();
            assert_eq!(parsed.archives.zip_name_encoding.as_str(), text);
            assert_eq!(parsed.archives.zip_name_encoding.code_page(), Some(page));
        }
    }

    #[test]
    fn comment_settings_default_and_round_trip() {
        use super::{CommentStorage, LegacyEncoding};
        use crate::code_page::CodePage;
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.comments.storage, CommentStorage::DescriptIon);
        assert_eq!(defaults.comments.legacy_encoding, LegacyEncoding::Auto);
        for (text, expected) in [
            ("descript_ion", CommentStorage::DescriptIon),
            ("xattr", CommentStorage::Xattr),
            ("registry", CommentStorage::DescriptIon),
        ] {
            let parsed: Config =
                toml::from_str(&format!("[comments]\nstorage = \"{text}\"\n")).unwrap();
            assert_eq!(parsed.comments.storage, expected, "{text}");
            assert!(parsed.comments.extra.is_empty());
        }
        let unknown: Config =
            toml::from_str("[comments]\nlegacy_encoding = \"koi8\"\nfuture = 1\n").unwrap();
        assert_eq!(unknown.comments.legacy_encoding, LegacyEncoding::Auto);
        assert!(unknown.comments.extra.contains_key("future"));
        // Every value is written as it is read, and maps to its code page.
        for value in LegacyEncoding::ALL {
            let text = value.as_str();
            let parsed: Config =
                toml::from_str(&format!("[comments]\nlegacy_encoding = \"{text}\"\n")).unwrap();
            assert_eq!(parsed.comments.legacy_encoding, value);
            assert_eq!(
                value.code_page().map(CodePage::number),
                text.strip_prefix("cp")
                    .map(|number| number.parse().unwrap())
            );
        }
        let mut configured = Config::default();
        configured.comments.storage = CommentStorage::Xattr;
        configured.comments.legacy_encoding = LegacyEncoding::Cp1250;
        assert_eq!(configured.comments.legacy_code_page(), CodePage::Cp1250);
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("storage = \"xattr\""), "{serialized}");
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(round_trip.comments, configured.comments);
    }

    #[test]
    fn browse_size_caps_default_to_none_and_round_trip() {
        let default = Config::default().archives;
        assert_eq!((default.entry_cap(), default.total_cap()), (None, None));
        let text = toml::to_string(&Config::default()).unwrap();
        assert!(text.contains("max_entry_bytes = 0"), "{text}");
        assert!(text.contains("max_total_bytes = 0"), "{text}");
        let capped: Config =
            toml::from_str("[archives]\nmax_entry_bytes = 5000\nmax_total_bytes = 9000").unwrap();
        assert_eq!(capped.archives.entry_cap(), Some(5000));
        assert_eq!(capped.archives.total_cap(), Some(9000));
        assert!(capped.archives.extra.is_empty());
        let again: Config = toml::from_str(&toml::to_string(&capped).unwrap()).unwrap();
        assert_eq!(again.archives, capped.archives);
    }

    #[test]
    fn enter_to_browse_defaults_on_reads_old_files_and_round_trips() {
        assert!(Config::default().archives.enter_to_browse);
        let old: Config = toml::from_str("[archives]\nenter_to_browse = false").unwrap();
        assert!(!old.archives.enter_to_browse);
        assert!(old.archives.extra.is_empty());
        let text = toml::to_string(&old).unwrap();
        assert!(text.contains("enter_to_browse = false"), "{text}");
        let again: Config = toml::from_str(&text).unwrap();
        assert!(!again.archives.enter_to_browse);
        assert!(again.archives.extra.is_empty());
    }

    #[test]
    fn thumbnail_size_defaults_round_trips_and_snaps_to_a_step() {
        assert_eq!(Config::default().appearance.thumbnail_size(), 128);
        let old: Config = toml::from_str("[appearance]\ntheme = \"dark\"").unwrap();
        assert_eq!(old.appearance.thumbnail_size, DEFAULT_THUMBNAIL_SIZE);
        let big: Config = toml::from_str("[appearance]\nthumbnail_size = 256").unwrap();
        assert_eq!(big.appearance.thumbnail_size(), 256);
        let again: Config = toml::from_str(&toml::to_string(&big).unwrap()).unwrap();
        assert_eq!(again.appearance.thumbnail_size, 256);
        assert!(again.appearance.extra.is_empty());
        for (written, read) in [
            (0, 128),
            (1, 48),
            (80, 64),
            (130, 128),
            (140, 128),
            (150, 160),
            (300, 256),
            (400, 384),
            (100_000, 512),
        ] {
            let config: Config =
                toml::from_str(&format!("[appearance]\nthumbnail_size = {written}")).unwrap();
            assert_eq!(config.appearance.thumbnail_size(), read, "{written}");
        }
    }

    #[test]
    fn thumbnail_sizes_step_through_the_list_and_stop_at_the_ends() {
        assert_eq!(step_thumbnail_size(128, true), Some(160));
        assert_eq!(step_thumbnail_size(128, false), Some(96));
        assert_eq!(step_thumbnail_size(48, false), None);
        assert_eq!(step_thumbnail_size(512, true), None);
        // An odd stored value is snapped before stepping.
        assert_eq!(step_thumbnail_size(130, true), Some(160));
        assert!(THUMBNAIL_SIZES.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(THUMBNAIL_SIZES.contains(&DEFAULT_THUMBNAIL_SIZE));
    }

    #[test]
    fn archive_thumbnails_default_on_read_old_files_and_round_trip() {
        assert!(Config::default().archives.thumbnails);
        let old: Config = toml::from_str("[archives]\nenabled = true").unwrap();
        assert!(old.archives.thumbnails);
        let off: Config = toml::from_str("[archives]\nthumbnails = false").unwrap();
        assert!(!off.archives.thumbnails);
        let again: Config = toml::from_str(&toml::to_string(&off).unwrap()).unwrap();
        assert!(!again.archives.thumbnails);
        assert!(again.archives.extra.is_empty());
    }

    #[test]
    fn follow_symlinks_defaults_off_and_round_trips() {
        assert!(!Config::default().file_ops.follow_symlinks);
        let legacy: Config = toml::from_str("[file_ops]\nbuffer_size_kib = 64\n").unwrap();
        assert!(!legacy.file_ops.follow_symlinks);
        let on: Config = toml::from_str("[file_ops]\nfollow_symlinks = true\n").unwrap();
        assert!(on.file_ops.follow_symlinks);
        let again: Config = toml::from_str(&toml::to_string(&on).unwrap()).unwrap();
        assert!(again.file_ops.follow_symlinks);
        assert!(again.file_ops.extra.is_empty());
    }

    #[test]
    fn the_owner_of_admin_copies_is_asked_about_and_round_trips() {
        use super::AdminCopyOwner;
        for (text, expected) in [
            ("", AdminCopyOwner::Ask),
            (
                "admin_copy_owner = \"target_folder\"",
                AdminCopyOwner::TargetFolder,
            ),
            ("admin_copy_owner = \"original\"", AdminCopyOwner::Original),
            (
                "admin_copy_owner = \"from the future\"",
                AdminCopyOwner::Ask,
            ),
        ] {
            let config: Config = toml::from_str(&format!("[file_ops]\n{text}\n")).unwrap();
            assert_eq!(config.file_ops.admin_copy_owner, expected, "{text}");
            let written = toml::to_string(&config).unwrap();
            let read: Config = toml::from_str(&written).unwrap();
            assert_eq!(read.file_ops.admin_copy_owner, expected, "{written}");
            assert!(written.contains(&format!("admin_copy_owner = \"{}\"", expected.as_str())));
        }
    }

    #[test]
    fn native_copy_defaults_on_and_round_trips() {
        assert!(Config::default().file_ops.native_copy);
        let legacy: Config = toml::from_str("[file_ops]\nbuffer_size_kib = 64\n").unwrap();
        assert!(legacy.file_ops.native_copy);
        let mut configured = Config::default();
        configured.file_ops.native_copy = false;
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("native_copy = false"));
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert!(!round_trip.file_ops.native_copy);
    }

    #[test]
    fn terminal_color_scheme_defaults_to_follow_and_round_trips() {
        use super::TerminalColorScheme;
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.terminal.color_scheme, TerminalColorScheme::Follow);
        for (text, expected) in [
            ("follow", TerminalColorScheme::Follow),
            ("dark", TerminalColorScheme::Dark),
            ("light", TerminalColorScheme::Light),
            ("solarized", TerminalColorScheme::Follow),
        ] {
            let parsed: Config =
                toml::from_str(&format!("[terminal]\ncolor_scheme = \"{text}\"\n")).unwrap();
            assert_eq!(parsed.terminal.color_scheme, expected, "{text}");
        }
        let mut configured = Config::default();
        configured.terminal.color_scheme = TerminalColorScheme::Dark;
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("color_scheme = \"dark\""));
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(round_trip.terminal, configured.terminal);
        assert!(TerminalColorScheme::Follow.is_dark(true));
        assert!(!TerminalColorScheme::Follow.is_dark(false));
        assert!(TerminalColorScheme::Dark.is_dark(false));
        assert!(!TerminalColorScheme::Light.is_dark(true));
    }

    #[test]
    fn command_line_focus_defaults_to_returning_and_round_trips() {
        let defaults: Config = toml::from_str("").unwrap();
        assert!(!defaults.terminal.keep_command_line_focus);
        let legacy: Config = toml::from_str("[terminal]\nshell = '/bin/sh'\n").unwrap();
        assert!(!legacy.terminal.keep_command_line_focus);
        assert_eq!(legacy.terminal.shell, "/bin/sh");

        let mut configured = Config::default();
        configured.terminal.keep_command_line_focus = true;
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("keep_command_line_focus = true"));
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(round_trip.terminal, configured.terminal);
    }

    #[test]
    fn command_line_output_defaults_to_on_error_and_round_trips() {
        use super::CommandLineOutput;
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(
            defaults.terminal.command_line_output,
            CommandLineOutput::OnError
        );
        for (text, expected) in [
            ("never", CommandLineOutput::Never),
            ("on_error", CommandLineOutput::OnError),
            ("always", CommandLineOutput::Always),
            ("sometimes", CommandLineOutput::OnError),
        ] {
            let parsed: Config =
                toml::from_str(&format!("[terminal]\ncommand_line_output = \"{text}\"\n")).unwrap();
            assert_eq!(parsed.terminal.command_line_output, expected, "{text}");
        }
        let mut configured = Config::default();
        configured.terminal.command_line_output = CommandLineOutput::Always;
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("command_line_output = \"always\""));
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(round_trip.terminal, configured.terminal);
        assert!(!CommandLineOutput::Never.shows(Some(1)));
        assert!(CommandLineOutput::OnError.shows(Some(2)));
        assert!(!CommandLineOutput::OnError.shows(Some(0)));
        assert!(!CommandLineOutput::OnError.shows(None));
        assert!(CommandLineOutput::Always.shows(Some(0)));
        assert!(CommandLineOutput::Always.shows(None));
    }

    #[test]
    fn windows_file_icons_default_on_and_round_trip() {
        assert!(Config::default().appearance.windows_file_icons);
        let legacy: Config = toml::from_str("[appearance]\ntheme = \"dark\"\n").unwrap();
        assert!(legacy.appearance.windows_file_icons);
        let mut configured = Config::default();
        configured.appearance.windows_file_icons = false;
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("windows_file_icons = false"));
        let back: Config = toml::from_str(&serialized).unwrap();
        assert!(!back.appearance.windows_file_icons);
    }

    #[test]
    fn hide_inactive_cursor_defaults_on_and_round_trips() {
        let defaults = Config::default();
        assert!(defaults.appearance.hide_inactive_cursor);
        let legacy: Config = toml::from_str("[appearance]\ntheme = \"dark\"\n").unwrap();
        assert!(legacy.appearance.hide_inactive_cursor);
        let mut configured = Config::default();
        configured.appearance.hide_inactive_cursor = false;
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("hide_inactive_cursor = false"));
        let back: Config = toml::from_str(&serialized).unwrap();
        assert!(!back.appearance.hide_inactive_cursor);
    }

    #[test]
    fn layout_density_defaults_to_the_skin_and_round_trips() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.appearance.layout_density, "skin");
        let legacy: Config = toml::from_str("[appearance]\nrow_density = 'compact'\n").unwrap();
        assert_eq!(legacy.appearance.layout_density, "skin");
        assert_eq!(legacy.appearance.row_density, "compact");

        let mut configured = Config::default();
        configured.appearance.layout_density = "compact".to_owned();
        let serialized = toml::to_string(&configured).unwrap();
        assert!(serialized.contains("layout_density = \"compact\""));
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(round_trip.appearance, configured.appearance);
    }

    #[test]
    fn fonts_default_to_system_and_round_trip() {
        let defaults: Config = toml::from_str("").unwrap();
        assert!(defaults.appearance.fonts.file_list.is_system_default());
        assert!(defaults.appearance.fonts.terminal.is_system_default());
        let legacy: Config = toml::from_str("[appearance]\nrow_density = 'compact'\n").unwrap();
        assert_eq!(legacy.appearance.fonts, super::FontsConfig::default());

        let mut configured = Config::default();
        configured.appearance.fonts.file_list =
            crate::fonts::FontSpec::new("DejaVu Serif", Some(14.0));
        configured.appearance.fonts.viewer = crate::fonts::FontSpec::new("DejaVu Sans Mono", None);
        let serialized = toml::to_string(&configured).unwrap();
        assert!(
            serialized.contains("family = \"DejaVu Serif\""),
            "{serialized}"
        );
        let legacy: Config =
            toml::from_str("[appearance.fonts]\nfile_list = ''\nviewer = 'Inter'\n").unwrap();
        assert!(legacy.appearance.fonts.file_list.is_system_default());
        assert_eq!(legacy.appearance.fonts.viewer.family, "Inter");
        let round_trip: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(round_trip.appearance, configured.appearance);
    }

    #[test]
    fn viewer_wrap_lines_defaults_to_off_and_round_trips() {
        assert!(!Config::default().viewer.wrap_lines);
        let wrapped: Config = toml::from_str("[viewer]\nwrap_lines = true\n").unwrap();
        assert!(wrapped.viewer.wrap_lines);
        let text = toml::to_string(&wrapped).unwrap();
        let again: Config = toml::from_str(&text).unwrap();
        assert!(again.viewer.wrap_lines);
        assert_eq!(again.viewer.open_in, super::ViewerOpenIn::WindowOverlay);
    }

    #[test]
    fn viewer_highlighting_defaults_to_on_with_a_32_mib_limit_and_round_trips() {
        let defaults = Config::default().viewer;
        assert!(defaults.highlight_syntax);
        assert_eq!(defaults.highlight_limit_mib, 32);
        assert_eq!(defaults.highlight_limit_bytes(), 32 * 1024 * 1024);
        let off: Config =
            toml::from_str("[viewer]\nhighlight_syntax = false\nhighlight_limit_mib = 4\n")
                .unwrap();
        assert!(!off.viewer.highlight_syntax);
        assert_eq!(off.viewer.highlight_limit_bytes(), 4 * 1024 * 1024);
        let again: Config = toml::from_str(&toml::to_string(&off).unwrap()).unwrap();
        assert_eq!(again.viewer, off.viewer);
        // Unrelated viewer keys leave highlighting on.
        let other: Config = toml::from_str("[viewer]\nwrap_lines = true\n").unwrap();
        assert!(other.viewer.highlight_syntax);
    }

    #[test]
    fn viewer_image_scale_defaults_to_fit_and_round_trips() {
        assert_eq!(
            Config::default().viewer.image_scale,
            super::ViewerImageScale::Fit
        );
        let original: Config = toml::from_str("[viewer]\nimage_scale = 'original'\n").unwrap();
        assert_eq!(
            original.viewer.image_scale,
            super::ViewerImageScale::Original
        );
        let text = toml::to_string(&original).unwrap();
        assert!(text.contains("image_scale = \"original\""), "{text}");
        let again: Config = toml::from_str(&text).unwrap();
        assert_eq!(again.viewer.image_scale, super::ViewerImageScale::Original);
        let unknown: Config = toml::from_str("[viewer]\nimage_scale = 'zoomed'\n").unwrap();
        assert_eq!(unknown.viewer.image_scale, super::ViewerImageScale::Fit);
    }

    #[test]
    fn viewer_opens_in_the_main_window_by_default() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.viewer.open_in, super::ViewerOpenIn::WindowOverlay);
        let separate: Config = toml::from_str("[viewer]\nopen_in = 'separate_window'\n").unwrap();
        assert_eq!(separate.viewer.open_in, super::ViewerOpenIn::SeparateWindow);
        assert!(
            toml::to_string(&separate)
                .unwrap()
                .contains("open_in = \"separate_window\"")
        );
        assert!(toml::from_str::<Config>("[viewer]\nopen_in = 'tab'\n").is_err());
        assert_eq!(
            super::ViewerOpenIn::WindowOverlay.as_str(),
            "window_overlay"
        );
    }

    #[test]
    fn search_opens_in_the_main_window_by_default() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.search.open_in, super::ViewerOpenIn::WindowOverlay);
        let separate: Config = toml::from_str("[search]\nopen_in = 'separate_window'\n").unwrap();
        assert_eq!(separate.search.open_in, super::ViewerOpenIn::SeparateWindow);
        assert!(
            toml::to_string(&separate)
                .unwrap()
                .contains("open_in = \"separate_window\"")
        );
        assert!(toml::from_str::<Config>("[search]\nopen_in = 'tab'\n").is_err());
    }

    #[test]
    fn tool_windows_open_in_the_main_window_by_default_and_round_trip() {
        let defaults: Config = toml::from_str("").unwrap();
        for value in [
            defaults.tool_windows.preferences,
            defaults.tool_windows.multi_rename,
            defaults.tool_windows.sync,
        ] {
            assert_eq!(value, super::ViewerOpenIn::WindowOverlay);
        }
        let configured: Config = toml::from_str(
            "[tool_windows]\npreferences = 'separate_window'\nsync = 'separate_window'\n",
        )
        .unwrap();
        assert_eq!(
            configured.tool_windows.preferences,
            super::ViewerOpenIn::SeparateWindow
        );
        assert_eq!(
            configured.tool_windows.multi_rename,
            super::ViewerOpenIn::WindowOverlay
        );
        let text = toml::to_string(&configured).unwrap();
        let again: Config = toml::from_str(&text).unwrap();
        assert_eq!(again.tool_windows, configured.tool_windows);
        assert!(toml::from_str::<Config>("[tool_windows]\nsync = 'tab'\n").is_err());
    }

    #[test]
    fn custom_columns_default_and_round_trip() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.custom_columns, []);
        let config: Config = toml::from_str(
            r#"
            [[custom_columns]]
            id = "owner"
            title = "Owner"
            template = '{entry["unix.uid"]}:{entry["unix.gid"]}'
            align = "end"
            future = 1

            [[custom_columns]]
            id = "plain"
            align = "sideways"
            "#,
        )
        .unwrap();
        assert_eq!(config.custom_columns.len(), 2);
        assert_eq!(config.custom_columns[0].align, super::ColumnAlign::End);
        assert_eq!(config.custom_columns[1].align, super::ColumnAlign::Start);
        assert_eq!(config.custom_columns[1].template, "");
        let text = toml::to_string(&config).unwrap();
        let reloaded: Config = toml::from_str(&text).unwrap();
        assert_eq!(reloaded.custom_columns, config.custom_columns);
        assert!(reloaded.custom_columns[0].extra.contains_key("future"));
    }

    #[test]
    fn color_rules_default_and_round_trip() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.color_rules, []);

        let configured = Config {
            color_rules: vec![super::ColorRuleConfig {
                mask: "*.rs;*.toml".to_owned(),
                css_class: "entry-color-blue".to_owned(),
            }],
            ..Config::default()
        };
        let round_trip: Config = toml::from_str(&toml::to_string(&configured).unwrap()).unwrap();
        assert_eq!(round_trip.color_rules, configured.color_rules);
    }
}

#[cfg(test)]
mod space_option_tests {
    use super::*;

    #[test]
    fn size_units_setting_reads_old_values_and_round_trips() {
        use crate::units::SizeFormat;
        let read = |v: &str| {
            toml::from_str::<Config>(&format!("[general]\nsize_units = \"{v}\""))
                .unwrap()
                .general
                .size_units
        };
        assert_eq!(Config::default().general.size_units, SizeFormat::AutoIec);
        assert_eq!(read("iec"), SizeFormat::AutoIec);
        assert_eq!(read("si"), SizeFormat::AutoSi);
        assert_eq!(read("bytes"), SizeFormat::Bytes);
        assert_eq!(read("fixed_gib"), SizeFormat::FixedGib);
        assert_eq!(read("bogus"), SizeFormat::AutoIec);
        let mut config = Config::default();
        config.general.size_units = SizeFormat::FixedMib;
        let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(again, config);
    }

    #[test]
    fn notifications_default_in_app_round_trip_and_fall_back() {
        assert_eq!(
            Config::default().general.notifications,
            NotificationMode::InApp
        );
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(config.general.notifications, NotificationMode::InApp);
        let config: Config = toml::from_str("[general]\nnotifications = \"system\"").unwrap();
        assert_eq!(config.general.notifications, NotificationMode::System);
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("notifications = \"system\""), "{text}");
        let again: Config = toml::from_str(&text).unwrap();
        assert_eq!(again, config);
        let config: Config = toml::from_str("[general]\nnotifications = \"bogus\"").unwrap();
        assert_eq!(config.general.notifications, NotificationMode::InApp);
    }

    #[test]
    fn space_moves_cursor_defaults_on_and_round_trips() {
        let config: Config = toml::from_str("").unwrap();
        assert!(config.general.space_moves_cursor);
        let config: Config = toml::from_str("[general]\nspace_moves_cursor = false").unwrap();
        assert!(!config.general.space_moves_cursor);
        let config: Config = toml::from_str("[general]\nspace_action = \"size_only\"").unwrap();
        assert_eq!(config.general.space_action, SpaceAction::SizeOnly);
        let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(again, config);
        assert_eq!(
            Config::default().general.space_action,
            SpaceAction::MarkAndSize
        );
        let config: Config = toml::from_str("[general]\nspace_action = \"bogus\"").unwrap();
        assert_eq!(config.general.space_action, SpaceAction::MarkAndSize);
        let config: Config = toml::from_str("[general]\nspace_moves_cursor = false").unwrap();
        let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(again, config);
    }

    #[test]
    fn right_click_round_trips_and_falls_back() {
        assert_eq!(
            Config::default().general.right_click,
            RightClick::LcmdWithSystem
        );
        for (text, value) in [
            ("lcmd_with_system", RightClick::LcmdWithSystem),
            ("lcmd", RightClick::Lcmd),
            ("system", RightClick::System),
        ] {
            let source = format!("[general]\nright_click = \"{text}\"");
            let config: Config = toml::from_str(&source).unwrap();
            assert_eq!(config.general.right_click, value);
            assert_eq!(value.as_str(), text);
            let again: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(again, config);
        }
        let config: Config = toml::from_str("[general]\nright_click = \"bogus\"").unwrap();
        assert_eq!(config.general.right_click, RightClick::LcmdWithSystem);
    }

    #[test]
    fn right_click_chooses_the_menu() {
        use RightClick::{Lcmd, LcmdWithSystem, System};
        // (setting, Shift, the system has a menu) -> (its menu opens, the entry)
        for (setting, shift, available, opens, entry) in [
            (LcmdWithSystem, false, true, false, true),
            (LcmdWithSystem, true, true, false, true),
            (LcmdWithSystem, false, false, false, false),
            (Lcmd, false, true, false, false),
            (Lcmd, true, true, false, false),
            (System, false, true, true, true),
            (System, true, true, false, true),
            (System, false, false, false, false),
        ] {
            assert_eq!(
                (
                    setting.opens_system_menu(shift, available),
                    setting.has_entry(available)
                ),
                (opens, entry),
                "{setting:?} {shift} {available}"
            );
        }
    }
}
