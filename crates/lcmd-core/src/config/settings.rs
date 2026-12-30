use crate::{Capabilities, n_};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    Toggle,
    Text,
    /// A colour: a hex or CSS colour text with a colour picker button.
    Color,
    /// The skins to choose from, with the folder button and the messages.
    Skin,
    /// Text that is usually picked from a list the application builds at run
    /// time (installed shells): the first entry is the empty value ("use the
    /// default"), the last "Other…" reveals a text field for any other value.
    TextOrChoice,
    Custom,
    Choice(&'static [(&'static str, &'static str)]),
    /// The interface language: "System default" plus the languages the
    /// application finds translations for (known only at run time).
    Language,
    /// An installed icon theme for file and folder icons: "Follow system"
    /// plus the themes found on the icon search path (known at run time).
    FileIconTheme,
    /// An installed icon theme for the interface icons, likewise.
    InterfaceIconTheme,
    Number {
        min: u64,
        max: u64,
    },
    /// A number picked from a fixed list of steps (ascending), shown as a
    /// choice: the thumbnail size.
    Steps(&'static [u64]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityRequirement {
    Always,
    Trash,
    Archives,
    /// `GVfs` serves SFTP (so there is a choice of clients).
    GvfsSftp,
    /// `GVfs` serves FTP or FTPS (so there is a choice of clients).
    GvfsFtp,
    /// An SSH agent runs.
    SshAgent,
    /// The same, one that keeps keys for a time and asks before their use.
    SshAgentLimits,
    /// The same, one that can ask (GNOME's cannot).
    SshAgentConfirm,
    /// The platform lists removable drives (the `GVfs` volume monitor).
    RemovableDrives,
    Terminal,
    NoTerminal,
    Flatpak,
    UnixPermissions,
    WindowsAttributes,
    /// The platform is Windows (a setting of its own platform support).
    Windows,
    /// lcmd looks for new releases itself (Windows).
    UpdateCheck,
    /// The system has a context menu that lcmd can open (Windows).
    SystemMenu,
    /// Comments can be kept in extended attributes (Linux).
    ExtendedAttributes,
    /// The toolkit can override the accent colour (always true: libadwaita 1.6+ is the minimum).
    AccentColors,
}

impl CapabilityRequirement {
    pub fn allows(self, capabilities: &Capabilities) -> bool {
        match self {
            Self::Always => true,
            Self::Trash => capabilities.trash,
            Self::Archives => capabilities.archive_support,
            Self::GvfsSftp => capabilities.gvfs_sftp,
            Self::GvfsFtp => capabilities.gvfs_ftp,
            Self::SshAgent => capabilities.ssh_agent,
            // Windows' OpenSSH agent and Pageant refuse both.
            Self::SshAgentLimits => capabilities.ssh_agent && !capabilities.windows_attrs,
            Self::SshAgentConfirm => {
                Self::SshAgentLimits.allows(capabilities) && capabilities.ssh_agent_confirm
            }
            Self::RemovableDrives => capabilities.network_gvfs,
            Self::Terminal => capabilities.terminal_embedded,
            Self::NoTerminal => !capabilities.terminal_embedded,
            Self::Flatpak => capabilities.flatpak_sandbox,
            Self::UnixPermissions => capabilities.unix_perms,
            Self::WindowsAttributes | Self::Windows => capabilities.windows_attrs,
            Self::UpdateCheck => capabilities.update_check,
            Self::SystemMenu => capabilities.system_menu,
            Self::ExtendedAttributes => capabilities.xattr_comments,
            Self::AccentColors => capabilities.accent_colors,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: SettingKind,
    pub visible_if: CapabilityRequirement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsPage {
    pub id: &'static str,
    pub title: &'static str,
    pub visible_if: CapabilityRequirement,
    pub settings: &'static [Setting],
}

const GENERAL: &[Setting] = &[
    Setting {
        key: "interface.language",
        label: n_!("Language"),
        kind: SettingKind::Language,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.confirm_delete",
        label: n_!("Confirm before deleting"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "associations",
        label: n_!("File associations"),
        kind: SettingKind::Custom,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "programs.run_on_enter",
        label: n_!("Run programs with Enter"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "programs.rules",
        label: n_!("Launch rules"),
        kind: SettingKind::Custom,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.use_trash",
        label: n_!("Move deletions to Trash"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Trash,
    },
    Setting {
        key: "general.restore_all_windows",
        label: n_!("Restore all windows at start"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.automount_removable",
        label: n_!("Mount removable drives when inserted"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::RemovableDrives,
    },
    Setting {
        key: "general.show_parent_entry",
        label: n_!("Show parent folder entry"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.size_units",
        label: n_!("Size units"),
        kind: SettingKind::Choice(&[
            ("auto_iec", n_!("Automatic (KiB, MiB, GiB)")),
            ("auto_si", n_!("Automatic, decimal (kB, MB, GB)")),
            ("bytes", n_!("Bytes")),
            ("fixed_kib", n_!("Always KiB")),
            ("fixed_mib", n_!("Always MiB")),
            ("fixed_gib", n_!("Always GiB")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.date_format",
        label: n_!("Date format"),
        kind: SettingKind::Text,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.editor_cmd",
        label: n_!("External editor command"),
        kind: SettingKind::Text,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.notifications",
        label: n_!("Notifications"),
        kind: SettingKind::Choice(&[("in-app", n_!("In the window")), ("system", n_!("System"))]),
        visible_if: CapabilityRequirement::Always,
    },
    // Shown in their own "Updates" group.
    Setting {
        key: "updates.check_automatically",
        label: n_!("Check for updates automatically"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::UpdateCheck,
    },
    Setting {
        key: "updates.channel",
        label: n_!("Update channel"),
        kind: SettingKind::Choice(&[
            // Translators: update channel: final releases only.
            ("stable", n_!("Stable")),
            // Translators: update channel: also versions published for testing.
            ("preview", n_!("Preview (beta)")),
        ]),
        visible_if: CapabilityRequirement::UpdateCheck,
    },
    // Shown in its own "Diagnostics" group.
    Setting {
        key: "general.diagnostic_log",
        label: n_!("Keep a diagnostic log"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
];

const TOOLBAR: &[Setting] = &[Setting {
    key: "toolbar",
    label: n_!("Toolbar commands"),
    kind: SettingKind::Custom,
    visible_if: CapabilityRequirement::Always,
}];

const USER_COMMANDS: &[Setting] = &[Setting {
    key: "user_commands",
    label: n_!("User commands"),
    kind: SettingKind::Custom,
    visible_if: CapabilityRequirement::Always,
}];

const KEYBOARD: &[Setting] = &[
    Setting {
        key: "keymap.bindings",
        label: n_!("Command shortcuts"),
        kind: SettingKind::Custom,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "command_palette.similar_terms",
        label: n_!("Find commands by similar terms"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.native_input",
        label: n_!("Use the system input method (IME)"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Windows,
    },
];

const PLACES: &[Setting] = &[Setting {
    key: "places.bookmarks",
    label: n_!("Bookmarks"),
    kind: SettingKind::Custom,
    visible_if: CapabilityRequirement::Always,
}];

const APPEARANCE: &[Setting] = &[
    Setting {
        key: "color_rules",
        label: n_!("Entry coloring rules"),
        kind: SettingKind::Custom,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.fonts",
        label: n_!("Fonts"),
        kind: SettingKind::Custom,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.skin",
        label: n_!("Skin"),
        kind: SettingKind::Skin,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.theme",
        label: n_!("Color scheme"),
        kind: SettingKind::Choice(&[
            ("skin", n_!("From the skin")),
            ("system", n_!("Follow system")),
            ("light", n_!("Light")),
            ("dark", n_!("Dark")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.accent_color",
        label: n_!("Accent color"),
        kind: SettingKind::Choice(&[
            ("skin", n_!("From the skin")),
            ("system", n_!("Follow system")),
            ("blue", n_!("Blue")),
            ("teal", n_!("Teal")),
            ("green", n_!("Green")),
            ("yellow", n_!("Yellow")),
            ("orange", n_!("Orange")),
            ("red", n_!("Red")),
            ("pink", n_!("Pink")),
            ("purple", n_!("Purple")),
            ("slate", n_!("Slate")),
        ]),
        visible_if: CapabilityRequirement::AccentColors,
    },
    Setting {
        key: "appearance.file_icon_theme",
        label: n_!("File icons"),
        kind: SettingKind::FileIconTheme,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.windows_file_icons",
        label: n_!("Use Windows file icons"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::WindowsAttributes,
    },
    Setting {
        key: "appearance.interface_icon_theme",
        label: n_!("Interface icons"),
        kind: SettingKind::InterfaceIconTheme,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.layout_density",
        label: n_!("Layout density"),
        kind: SettingKind::Choice(&[
            ("skin", n_!("From the skin")),
            ("regular", n_!("Regular")),
            ("compact", n_!("Compact")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.row_density",
        label: n_!("Row density"),
        kind: SettingKind::Choice(&[
            ("compact", n_!("Compact")),
            ("comfortable", n_!("Comfortable")),
            ("spacious", n_!("Spacious")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.icon_size",
        label: n_!("Icon size"),
        kind: SettingKind::Number { min: 16, max: 48 },
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.thumbnail_size",
        label: n_!("Thumbnail size"),
        kind: SettingKind::Steps(&[48, 64, 96, 128, 160, 192, 256, 384, 512]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.mark_color",
        label: n_!("Mark color"),
        kind: SettingKind::Color,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.show_hidden",
        label: n_!("Show hidden files"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.hide_inactive_cursor",
        label: n_!("Hide the cursor in the inactive panel"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.show_toolbar",
        label: n_!("Show toolbar"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.show_button_bar",
        label: n_!("Show function-key bar"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.show_command_line",
        label: n_!("Show command line"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.show_status_bars",
        label: n_!("Show status bars"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "appearance.show_tab_bars",
        label: n_!("Tab bars"),
        kind: SettingKind::Choice(&[
            ("auto", n_!("Automatic")),
            ("always", n_!("Always")),
            ("never", n_!("Never")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
];

const PANELS: &[Setting] = &[
    Setting {
        key: "patterns.saved",
        label: n_!("Saved patterns"),
        kind: SettingKind::Custom,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.space_action",
        label: n_!("Space key"),
        kind: SettingKind::Choice(&[
            ("mark_and_size", n_!("Mark and size")),
            ("size_only", n_!("Size only")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.space_moves_cursor",
        label: n_!("Space moves to the next item"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.right_click",
        label: n_!("Right click opens"),
        kind: SettingKind::Choice(&[
            // Translators: choice of the setting "Right click opens".
            (
                "lcmd_with_system",
                n_!("lcmd's menu, with “System menu” in it"),
            ),
            // Translators: choice of the setting "Right click opens".
            ("lcmd", n_!("Only lcmd's menu")),
            // Translators: choice of the setting "Right click opens".
            ("system", n_!("Only the system's menu")),
        ]),
        visible_if: CapabilityRequirement::SystemMenu,
    },
    Setting {
        key: "general.quick_filter_mode",
        label: n_!("Quick filter matching"),
        kind: SettingKind::Choice(&[
            ("starts_with", n_!("Starts with")),
            ("ends_with", n_!("Ends with")),
            ("contains", n_!("Contains")),
            ("regex", n_!("Regular expression")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "general.extension_display",
        label: n_!("File extension"),
        kind: SettingKind::Choice(&[
            ("in_name", n_!("In the Name column")),
            ("separate", n_!("Separate column")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "panels.sort_ignore_case",
        label: n_!("Ignore case when sorting names"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "panels.sort_by_language",
        label: n_!("Sort names by the rules of your language"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "layout.orientation",
        label: n_!("Panel orientation"),
        kind: SettingKind::Choice(&[
            ("auto", n_!("Automatic")),
            ("horizontal", n_!("Side by side")),
            ("vertical", n_!("Stacked")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "layout.visible_panels",
        label: n_!("Visible panels"),
        kind: SettingKind::Choice(&[
            ("both", n_!("Both panels")),
            ("left", n_!("Only left")),
            ("right", n_!("Only right")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "layout.auto_single_panel",
        label: n_!("Show one panel in narrow windows"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "layout.auto_single_panel_width",
        label: n_!("Narrow window width (pixels)"),
        kind: SettingKind::Number {
            min: 400,
            max: 4000,
        },
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "panels.git_status",
        label: n_!("Show Git status"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "view_modes",
        label: n_!("View modes and columns"),
        kind: SettingKind::Custom,
        visible_if: CapabilityRequirement::Always,
    },
];

const FILE_OPERATIONS: &[Setting] = &[
    Setting {
        key: "file_ops.confirm_copy",
        label: n_!("Confirm before copying"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.confirm_move",
        label: n_!("Confirm before moving"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.conflict_policy",
        label: n_!("When files conflict"),
        kind: SettingKind::Choice(&[
            ("ask", n_!("Ask")),
            ("skip", n_!("Skip")),
            ("replace", n_!("Overwrite")),
            ("overwrite_older", n_!("Overwrite if newer")),
            ("overwrite_smaller", n_!("Overwrite if smaller")),
            ("overwrite_larger", n_!("Overwrite if larger")),
            ("skip_same", n_!("Skip if same size and date")),
            ("rename", n_!("Auto rename")),
            ("rename_existing", n_!("Rename the existing file")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.buffer_size_kib",
        label: n_!("Copy buffer size (KiB)"),
        kind: SettingKind::Number {
            min: 64,
            max: 65536,
        },
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.max_parallel_jobs",
        label: n_!("Parallel operations"),
        kind: SettingKind::Number { min: 1, max: 32 },
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.verify_after_copy",
        label: n_!("Verify files after copying"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.follow_symlinks",
        label: n_!("Copy what symbolic links point to"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.native_copy",
        label: n_!("Use fast native copy (reflink / in-kernel copy) when possible"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "file_ops.admin_copy_owner",
        label: n_!("Owner of files copied in administrator mode"),
        kind: SettingKind::Choice(&[
            ("ask", n_!("Ask")),
            ("target_folder", n_!("Owner of the target folder")),
            ("original", n_!("Original owner")),
        ]),
        visible_if: CapabilityRequirement::UnixPermissions,
    },
    Setting {
        key: "comments.storage",
        label: n_!("Keep file comments in"),
        kind: SettingKind::Choice(COMMENT_STORAGES),
        visible_if: CapabilityRequirement::ExtendedAttributes,
    },
    Setting {
        key: "comments.keep_in_sync",
        label: n_!("Keep comments with their files when copying, moving or deleting"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "comments.legacy_encoding",
        label: n_!("Encoding of old comment files"),
        kind: SettingKind::Choice(LEGACY_ENCODINGS),
        visible_if: CapabilityRequirement::Always,
    },
];

/// The choices of `comments.storage` (the values of `CommentStorage`).
const COMMENT_STORAGES: &[(&str, &str)] = &[
    ("descript_ion", n_!("A descript.ion file in each folder")),
    ("xattr", n_!("Extended attribute (user.xdg.comment)")),
];

/// The choices of `comments.legacy_encoding` (the values of `LegacyEncoding`).
const LEGACY_ENCODINGS: &[(&str, &str)] = &[
    ("auto", n_!("Automatic (from the interface language)")),
    ("cp1250", n_!("Windows Central European (CP1250)")),
    ("cp1251", n_!("Windows Cyrillic (CP1251)")),
    ("cp1252", n_!("Windows Western European (CP1252)")),
    ("cp437", n_!("DOS Latin US (CP437)")),
    ("cp850", n_!("DOS Western European (CP850)")),
    ("cp852", n_!("DOS Central European (CP852)")),
    ("cp866", n_!("DOS Cyrillic (CP866)")),
    ("cp855", n_!("DOS Cyrillic, IBM (CP855)")),
    ("cp737", n_!("DOS Greek (CP737)")),
    ("cp869", n_!("DOS Greek 2 (CP869)")),
    ("cp857", n_!("DOS Turkish (CP857)")),
    ("cp775", n_!("DOS Baltic (CP775)")),
    ("cp862", n_!("DOS Hebrew (CP862)")),
    ("cp860", n_!("DOS Portuguese (CP860)")),
    ("cp861", n_!("DOS Icelandic (CP861)")),
    ("cp863", n_!("DOS Canadian French (CP863)")),
    ("cp865", n_!("DOS Nordic (CP865)")),
];

const ARCHIVES: &[Setting] = &[
    Setting {
        key: "archives.enabled",
        label: n_!("Enable archive support"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Archives,
    },
    Setting {
        key: "archives.enter_to_browse",
        label: n_!("Open archives and disk images with Enter"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Archives,
    },
    Setting {
        key: "archives.confirm_open",
        label: n_!("Ask before opening files from archives"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Archives,
    },
    Setting {
        key: "archives.thumbnails",
        label: n_!("Thumbnails inside archives and disk images"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Archives,
    },
    Setting {
        key: "archives.max_preview_bytes",
        label: n_!("Maximum preview size (bytes)"),
        kind: SettingKind::Number {
            min: 0,
            max: i32::MAX as u64,
        },
        visible_if: CapabilityRequirement::Archives,
    },
    Setting {
        key: "archives.zip_name_encoding",
        label: n_!("File names in old ZIP and RAR archives"),
        kind: SettingKind::Choice(ZIP_NAME_ENCODINGS),
        visible_if: CapabilityRequirement::Archives,
    },
];

/// The choices of `archives.zip_name_encoding` (the values of
/// `ZipNameEncoding`).
const ZIP_NAME_ENCODINGS: &[(&str, &str)] = &[
    ("auto", n_!("Automatic (from the interface language)")),
    ("cp437", n_!("DOS Latin US (CP437)")),
    ("cp850", n_!("DOS Western European (CP850)")),
    ("cp852", n_!("DOS Central European (CP852)")),
    ("cp866", n_!("DOS Cyrillic (CP866)")),
    ("cp855", n_!("DOS Cyrillic, IBM (CP855)")),
    ("cp737", n_!("DOS Greek (CP737)")),
    ("cp869", n_!("DOS Greek 2 (CP869)")),
    ("cp857", n_!("DOS Turkish (CP857)")),
    ("cp775", n_!("DOS Baltic (CP775)")),
    ("cp862", n_!("DOS Hebrew (CP862)")),
    ("cp860", n_!("DOS Portuguese (CP860)")),
    ("cp861", n_!("DOS Icelandic (CP861)")),
    ("cp863", n_!("DOS Canadian French (CP863)")),
    ("cp865", n_!("DOS Nordic (CP865)")),
];

const WINDOW_CHOICES: &[(&str, &str)] = &[
    ("window_overlay", n_!("Inside the main window")),
    ("separate_window", n_!("In a separate window")),
];

const IMAGE_SCALE_CHOICES: &[(&str, &str)] = &[
    ("fit", n_!("Fit to window")),
    ("original", n_!("Original size")),
];

const TOOL_WINDOWS: &[Setting] = &[
    Setting {
        key: "viewer.open_in",
        label: n_!("Open the viewer (F3)"),
        kind: SettingKind::Choice(WINDOW_CHOICES),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "viewer.wrap_lines",
        label: n_!("Wrap long lines in the viewer"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "viewer.highlight_syntax",
        label: n_!("Color text by syntax in the viewer"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "viewer.highlight_limit_mib",
        label: n_!("Largest file with syntax colors (MiB)"),
        kind: SettingKind::Number { min: 1, max: 1024 },
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "viewer.image_scale",
        label: n_!("Show images in the viewer"),
        kind: SettingKind::Choice(IMAGE_SCALE_CHOICES),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "viewer.remember_view",
        label: n_!("Remember the view for each file type"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "search.open_in",
        label: n_!("Open the search (Alt+F7)"),
        kind: SettingKind::Choice(WINDOW_CHOICES),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "tool_windows.preferences",
        label: n_!("Open preferences"),
        kind: SettingKind::Choice(WINDOW_CHOICES),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "tool_windows.multi_rename",
        label: n_!("Open multi-rename"),
        kind: SettingKind::Choice(WINDOW_CHOICES),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "tool_windows.sync",
        label: n_!("Open synchronize folders"),
        kind: SettingKind::Choice(WINDOW_CHOICES),
        visible_if: CapabilityRequirement::Always,
    },
];

const NETWORK: &[Setting] = &[
    Setting {
        key: "network.connect_timeout_seconds",
        label: n_!("Connection timeout (seconds)"),
        kind: SettingKind::Number { min: 1, max: 3600 },
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "network.credential_storage",
        label: n_!("Save passwords of network locations"),
        kind: SettingKind::Choice(&[
            ("automatic", n_!("Automatic (keyring when available)")),
            ("encrypted", n_!("Encrypted in settings")),
            ("never", n_!("Never store")),
        ]),
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "network.sftp_builtin",
        label: n_!("SFTP: use the built-in client instead of GVfs"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::GvfsSftp,
    },
    Setting {
        key: "network.ftp_builtin",
        label: n_!("FTP and FTPS: use the built-in client instead of GVfs"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::GvfsFtp,
    },
    Setting {
        key: "network.add_key_to_agent",
        label: n_!("Add SSH keys to the agent"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::SshAgent,
    },
    Setting {
        key: "network.agent_key_lifetime",
        label: n_!("Keep an added SSH key"),
        kind: SettingKind::Choice(&[
            ("agent", n_!("As long as the agent keeps keys")),
            ("1h", n_!("For 1 hour")),
            ("8h", n_!("For 8 hours")),
            ("1d", n_!("For 1 day")),
        ]),
        visible_if: CapabilityRequirement::SshAgentLimits,
    },
    Setting {
        key: "network.agent_key_confirm",
        label: n_!("Confirm each use of an added SSH key"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::SshAgentConfirm,
    },
];

const TERMINAL: &[Setting] = &[
    Setting {
        key: "terminal.shell",
        label: n_!("Shell"),
        kind: SettingKind::TextOrChoice,
        visible_if: CapabilityRequirement::Terminal,
    },
    Setting {
        key: "terminal.color_scheme",
        label: n_!("Terminal colors"),
        kind: SettingKind::Choice(&[
            ("follow", n_!("Follow the app")),
            ("dark", n_!("Always dark")),
            ("light", n_!("Always light")),
        ]),
        visible_if: CapabilityRequirement::Terminal,
    },
    Setting {
        key: "terminal.follow_active_directory",
        label: n_!("Follow active folder"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Terminal,
    },
    Setting {
        key: "terminal.external_command",
        label: n_!("External terminal command"),
        kind: SettingKind::Text,
        visible_if: CapabilityRequirement::NoTerminal,
    },
    Setting {
        key: "terminal.keep_command_line_focus",
        label: n_!("Keep focus in command line after running a command"),
        kind: SettingKind::Toggle,
        visible_if: CapabilityRequirement::Always,
    },
    Setting {
        key: "terminal.command_line_output",
        label: n_!("Show terminal after a command line command"),
        kind: SettingKind::Choice(&[
            ("never", n_!("Don't show output")),
            ("on_error", n_!("Show output on error")),
            ("always", n_!("Always show output")),
        ]),
        visible_if: CapabilityRequirement::Terminal,
    },
];

/// Where the application reads each Preferences key (`file:function`), kept by
/// hand next to the schema. [`every_setting_has_a_registered_reader`] fails when
/// a key is added without an entry, so a setting cannot be shown in
/// Preferences without the application using it. Writing the entry means
/// checking that the reader exists and that a test changes the setting.
const SETTING_READERS: &[(&str, &str)] = &[
    (
        "updates.check_automatically",
        "window/updates.rs: check_if_due",
    ),
    ("updates.channel", "window/updates.rs: request"),
    ("interface.language", "i18n.rs: init (at startup)"),
    (
        "general.confirm_delete",
        "operations.rs: Operations::delete",
    ),
    (
        "associations",
        "interactions.rs: Interactions::open_association",
    ),
    ("general.use_trash", "operations.rs: Operations::delete"),
    ("programs.run_on_enter", "window.rs: activate_selected"),
    ("programs.rules", "run_program.rs: decide"),
    (
        "general.restore_all_windows",
        "application.rs: restore_set (at startup)",
    ),
    (
        "general.automount_removable",
        "drives.rs: automount_inserted",
    ),
    (
        "general.native_input",
        "input_method.rs: configure (at startup)",
    ),
    (
        "general.diagnostic_log",
        "diagnostics/mod.rs: apply_setting",
    ),
    (
        "general.show_parent_entry",
        "window.rs: apply_settings_update",
    ),
    ("general.size_units", "window.rs: apply_settings_update"),
    ("general.date_format", "window.rs: apply_settings_update"),
    (
        "general.editor_cmd",
        "interactions.rs: Interactions::open_editor",
    ),
    ("toolbar", "window.rs: apply_settings_update"),
    (
        "user_commands",
        "user_commands.rs: sync_commands (every change and at startup)",
    ),
    ("keymap.bindings", "window.rs: apply_settings_update"),
    (
        "command_palette.similar_terms",
        "command_palette.rs: open (read each time the palette opens)",
    ),
    ("places.bookmarks", "bookmarks.rs: Bookmarks::bookmarks"),
    ("color_rules", "window.rs: apply_settings_update"),
    ("appearance.fonts", "window.rs: apply_font_settings"),
    ("appearance.skin", "skins.rs: update"),
    ("appearance.theme", "window.rs: apply_settings_update"),
    (
        "appearance.accent_color",
        "window.rs: apply_settings_update",
    ),
    (
        "appearance.file_icon_theme",
        "file_icons.rs: apply_settings (panel icons)",
    ),
    (
        "appearance.interface_icon_theme",
        "file_icons.rs: apply_interface_theme",
    ),
    (
        "appearance.windows_file_icons",
        "theming.rs: apply_file_theme (shell icons)",
    ),
    (
        "appearance.layout_density",
        "window.rs: apply_layout_density",
    ),
    (
        "appearance.row_density",
        "window.rs: apply_visual_appearance",
    ),
    ("appearance.icon_size", "window.rs: apply_visual_appearance"),
    (
        "appearance.thumbnail_size",
        "column_view.rs: create_grid_factory",
    ),
    (
        "appearance.mark_color",
        "window.rs: apply_visual_appearance",
    ),
    ("general.show_hidden", "window.rs: apply_settings_update"),
    (
        "appearance.hide_inactive_cursor",
        "window.rs: apply_inactive_cursor",
    ),
    (
        "appearance.show_toolbar",
        "window.rs: apply_settings_update",
    ),
    (
        "appearance.show_button_bar",
        "window.rs: apply_settings_update",
    ),
    (
        "appearance.show_command_line",
        "window.rs: apply_settings_update",
    ),
    (
        "appearance.show_status_bars",
        "window.rs: apply_settings_update",
    ),
    (
        "appearance.show_tab_bars",
        "window.rs: apply_settings_update",
    ),
    ("patterns.saved", "pattern_dialog.rs: pattern dialog"),
    ("general.space_action", "shortcuts.rs: mark actions"),
    ("general.space_moves_cursor", "shortcuts.rs: mark actions"),
    (
        "general.right_click",
        "system_menu.rs: LcmdWindow::right_click",
    ),
    ("general.notifications", "notice.rs: LcmdWindow::notify"),
    (
        "general.quick_filter_mode",
        "window.rs: apply_settings_update",
    ),
    (
        "general.extension_display",
        "window.rs: apply_settings_update",
    ),
    ("layout.orientation", "window.rs: apply_settings_update"),
    ("layout.visible_panels", "window.rs: apply_settings_update"),
    ("layout.auto_single_panel", "window.rs: apply_auto_panels"),
    (
        "layout.auto_single_panel_width",
        "window.rs: apply_auto_panels",
    ),
    ("panels.git_status", "window.rs: apply_settings_update"),
    ("panels.sort_ignore_case", "name_order.rs: apply"),
    ("panels.sort_by_language", "name_order.rs: apply"),
    ("view_modes", "window.rs: set_view_modes"),
    (
        "file_ops.confirm_copy",
        "operations.rs: Operations::transfer",
    ),
    (
        "file_ops.confirm_move",
        "operations.rs: Operations::transfer",
    ),
    (
        "file_ops.conflict_policy",
        "operations.rs: Operations::default_policy",
    ),
    (
        "file_ops.buffer_size_kib",
        "operations.rs: Operations::buffer_size",
    ),
    (
        "file_ops.max_parallel_jobs",
        "window.rs: apply_settings_update",
    ),
    (
        "file_ops.verify_after_copy",
        "operations.rs: Operations::verify_after_copy",
    ),
    (
        "file_ops.follow_symlinks",
        "operations.rs: Operations::follow_symlinks",
    ),
    (
        "file_ops.native_copy",
        "operations.rs: Operations::native_copy",
    ),
    (
        "file_ops.admin_copy_owner",
        "elevate.rs: enter, window.rs: apply_settings_update",
    ),
    ("archives.enabled", "window.rs: open of archives"),
    ("archives.enter_to_browse", "window.rs: activate_selected"),
    ("archives.confirm_open", "archive_open.rs: open"),
    ("archives.thumbnails", "column_view.rs: request_thumbnail"),
    (
        "archives.max_preview_bytes",
        "viewer_integration.rs: archive preview, unpacked compressed files",
    ),
    (
        "archives.zip_name_encoding",
        "lcmd-core zip_format.rs: zip_member_name (index, Unpack, Pack); rar_format.rs and \
         ops/archive/external.rs rar_entries: rar::list_archive (index, Unpack, Test)",
    ),
    (
        "comments.storage",
        "comments_ui.rs: CommentSource (listing, edit, status bar)",
    ),
    (
        "comments.legacy_encoding",
        "comments_ui.rs: CommentSource (decoding of descript.ion)",
    ),
    (
        "comments.keep_in_sync",
        "operations.rs: Operations::submit_with (copy, move, rename, delete jobs)",
    ),
    ("viewer.open_in", "viewer_integration.rs: inline_wanted"),
    (
        "viewer.wrap_lines",
        "viewer_integration.rs: apply_wrap_setting",
    ),
    (
        "viewer.image_scale",
        "viewer_integration.rs: attach_image_scale_setting",
    ),
    (
        "viewer.highlight_syntax",
        "viewer_integration.rs: attach_highlight_setting",
    ),
    (
        "viewer.highlight_limit_mib",
        "viewer_integration.rs: attach_highlight_setting",
    ),
    (
        "viewer.remember_view",
        "viewer/view_memory.rs: ViewMemory::recall",
    ),
    ("search.open_in", "search_window.rs: open"),
    ("tool_windows.preferences", "settings.rs: open"),
    ("tool_windows.multi_rename", "multi_rename.rs: open"),
    ("tool_windows.sync", "sync_window.rs: open"),
    ("network.connect_timeout_seconds", "network.rs: connect"),
    ("network.credential_storage", "credentials.rs: save"),
    ("network.sftp_builtin", "network/sftp.rs: active"),
    ("network.ftp_builtin", "network/ftp.rs: active"),
    (
        "network.add_key_to_agent",
        "network/ssh.rs: AgentOptions::new",
    ),
    (
        "network.agent_key_lifetime",
        "network/ssh.rs: AgentOptions::new",
    ),
    (
        "network.agent_key_confirm",
        "network/ssh.rs: AgentOptions::new",
    ),
    ("terminal.shell", "terminal.rs: spawn"),
    ("terminal.color_scheme", "terminal.rs: dark"),
    ("terminal.follow_active_directory", "terminal.rs: follow"),
    ("terminal.external_command", "external_terminal.rs: launch"),
    (
        "terminal.keep_command_line_focus",
        "window.rs: command line",
    ),
    (
        "terminal.command_line_output",
        "window.rs: command_line_finished",
    ),
];

const SETTINGS_PAGES: &[SettingsPage] = &[
    SettingsPage {
        id: "general",
        title: n_!("General"),
        visible_if: CapabilityRequirement::Always,
        settings: GENERAL,
    },
    SettingsPage {
        id: "appearance",
        title: n_!("Appearance"),
        visible_if: CapabilityRequirement::Always,
        settings: APPEARANCE,
    },
    SettingsPage {
        id: "panels",
        title: n_!("Panels and layout"),
        visible_if: CapabilityRequirement::Always,
        settings: PANELS,
    },
    SettingsPage {
        id: "places",
        title: n_!("Places"),
        visible_if: CapabilityRequirement::Always,
        settings: PLACES,
    },
    SettingsPage {
        id: "toolbar",
        title: n_!("Toolbar and buttons"),
        visible_if: CapabilityRequirement::Always,
        settings: TOOLBAR,
    },
    SettingsPage {
        id: "user-commands",
        title: n_!("User commands"),
        visible_if: CapabilityRequirement::Always,
        settings: USER_COMMANDS,
    },
    SettingsPage {
        id: "keyboard",
        title: n_!("Keyboard"),
        visible_if: CapabilityRequirement::Always,
        settings: KEYBOARD,
    },
    SettingsPage {
        id: "file-operations",
        title: n_!("File operations"),
        visible_if: CapabilityRequirement::Always,
        settings: FILE_OPERATIONS,
    },
    SettingsPage {
        id: "archives",
        title: n_!("Archives"),
        visible_if: CapabilityRequirement::Archives,
        settings: ARCHIVES,
    },
    SettingsPage {
        id: "tool-windows",
        // Translators: Preferences page about the tool windows (search,
        // synchronize, viewer), i.e. application windows; not the operating
        // system Microsoft Windows.
        title: n_!("Windows"),
        visible_if: CapabilityRequirement::Always,
        settings: TOOL_WINDOWS,
    },
    SettingsPage {
        id: "network",
        title: n_!("Network"),
        visible_if: CapabilityRequirement::Always,
        settings: NETWORK,
    },
    SettingsPage {
        id: "terminal",
        title: n_!("Terminal"),
        visible_if: CapabilityRequirement::Always,
        settings: TERMINAL,
    },
    // Its rows are the plugins found, not settings (lcmd-app draws them).
    SettingsPage {
        id: "plugins",
        title: n_!("Plugins"),
        visible_if: CapabilityRequirement::Always,
        settings: &[],
    },
];

pub struct SettingsSchema;

impl SettingsSchema {
    /// Optional explanatory text shown under a setting's label.
    pub fn description(key: &str) -> Option<&'static str> {
        match key {
            "interface.language" => Some(n_!(
                "Applies after restarting lcmd. System default follows the language of \
                 the operating system; the text stays in English where a translation is \
                 missing."
            )),
            "updates.check_automatically" => Some(n_!(
                "Sends a request to GitHub about once a day, with nothing about you \
                 or your files."
            )),
            "updates.channel" => Some(n_!(
                "Preview also offers beta versions and release candidates."
            )),
            "general.editor_cmd" => Some(n_!(
                "Empty: the default text editor of the desktop. %f or {} stands for the \
                 file; without one the file is added at the end."
            )),
            "layout.auto_single_panel" => Some(n_!(
                "Hides the inactive panel when the width of the window falls below the \
                 width set below, at startup and when the window is resized, and shows \
                 both panels again when it grows. Showing or hiding panels by hand still \
                 works and wins until the width crosses the limit again."
            )),
            "layout.auto_single_panel_width" => Some(n_!(
                "The window width, not the width of the panels. Applies at once."
            )),
            "general.confirm_delete" => Some(n_!(
                "When off, Delete moves items to the trash without asking. \
                 Permanent deletion always asks, and so does Delete where there \
                 is no trash: on a server, in an archive or in administrator \
                 mode."
            )),
            "file_ops.confirm_copy" => Some(n_!(
                "When off, Copy (F5) copies to the folder of the other panel at once. \
                 The box still opens where this cannot be done, such as with both \
                 panels in the same folder, and with “Copy with options”."
            )),
            "file_ops.confirm_move" => Some(n_!(
                "When off, Move (F6) moves to the folder of the other panel at once. \
                 The box still opens where this cannot be done, such as with both \
                 panels in the same folder, and with “Move with options”."
            )),
            "file_ops.conflict_policy" => {
                Some(n_!("“Skip if same size and date” does not compare the \
                 contents, and still asks about the files that differ."))
            }
            "command_palette.similar_terms" => {
                Some(n_!("Also match synonyms and the English names."))
            }
            "general.restore_all_windows" => Some(n_!(
                "When off, the next start opens only the window that was closed last. \
                 When on, it opens every window that was open when lcmd quit. Applies \
                 at the next start."
            )),
            "general.automount_removable" => Some(n_!(
                "When on, a USB stick or card that is plugged in is mounted at once \
                 (a locked drive asks for its passphrase). When off, it is listed in \
                 Places as not mounted and mounted when you open it. Turn it on if your \
                 desktop does not mount drives itself. Applies to drives plugged in \
                 from now on."
            )),
            "general.native_input" => Some(n_!(
                "When off, lcmd does not use the Windows input method for text fields. \
                 This avoids crashes seen in GTK's Windows input method support, but \
                 input methods for Chinese, Japanese, Korean and similar scripts stop \
                 working in lcmd. Dead keys and AltGr letters of your keyboard layout \
                 keep working. Applies after restart; --no-native-input or \
                 LCMD_NATIVE_INPUT=0 turns it off for one run."
            )),
            "general.diagnostic_log" => Some(n_!(
                "When on, lcmd writes a log of warnings from GTK and GLib, panics and \
                 the latest steps (commands run, windows and dialogs opened, focus \
                 changes, kinds of jobs) to the log folder, to help find the cause of a \
                 crash. The steps it records (commands, windows, dialogs, focus, kinds of \
                 jobs) never contain file names, typed text, passwords or addresses, but \
                 warnings from GTK and GLib and panic messages are written as they are \
                 and may name files, folders or servers (your home folder is shown as \
                 ~, and user names and passwords in web addresses are hidden). Look \
                 through the log before you send it. Nothing is sent anywhere. Keeps the last 5 files of up to 5 MiB. --diagnostics or \
                 LCMD_DIAGNOSTICS=1 turns it on for one run."
            )),
            "general.use_trash" => Some(n_!(
                "When off, Delete removes items permanently (after asking) instead of \
                 moving them to the trash. Shift+Delete is always permanent."
            )),
            "file_ops.buffer_size_kib" => Some(n_!(
                "Read/write buffer of copies that do not use the kernel copy, and of \
                 verification. Applies to the next operation."
            )),
            "file_ops.max_parallel_jobs" => Some(n_!(
                "How many file operations run at once; the others wait in the queue."
            )),
            "programs.run_on_enter" => Some(n_!(
                "Executable files (scripts, binaries, AppImages; on Windows .exe, .bat, \
                 .cmd, .ps1 and .msi) start instead of opening as documents. Shift+Enter \
                 always opens them as documents. Files in archives and on remote or \
                 cloud locations never run. Launch rules with “Open with…” apply also \
                 when this is off."
            )),
            "archives.max_preview_bytes" => Some(n_!(
                "The most that is read of a file in an archive or on a server to view it, \
                 and the most that the viewer shows of a compressed file such as a .gz log."
            )),
            "archives.enter_to_browse" => Some(n_!(
                "When off, Enter opens them in their default application. Right arrow and \
                 Ctrl+Page Down always open them like folders."
            )),
            "archives.confirm_open" => Some(n_!(
                "Enter on a file inside an archive or disk image unpacks it to a \
                 temporary folder and opens a copy. Pictures, PDF, plain text, music \
                 and video open at once. Other files are asked about first; when off, \
                 they are not, except programs, scripts and shortcuts, which always \
                 are."
            )),
            "appearance.thumbnail_size" => Some(n_!(
                "The size of the previews in the Thumbnails view, in pixels. Ctrl+plus, \
                 Ctrl+minus and Ctrl+/ in that view make them larger, smaller and the \
                 default size. Above 128 pixels the sharper large thumbnails are made \
                 and kept in the thumbnail cache."
            )),
            "archives.zip_name_encoding" => Some(n_!(
                "ZIP and RAR archives made by DOS and older Windows tools store file \
                 names in the code page of the system that made them, without saying \
                 which. Automatic uses the one DOS used with the interface language. \
                 Names stored as Unicode are not affected. On Windows, 7-Zip and unrar \
                 read the names of RAR archives with the code page of the system \
                 instead. Applies when an archive is next opened."
            )),
            "comments.storage" => Some(n_!(
                "The comment of a file or folder (Edit comment, Alt+Z) is kept in a \
                 descript.ion file in its folder, which Total Commander, FAR and \
                 Double Commander read too, or in the extended attribute \
                 user.xdg.comment of the file (local files only). Comments already \
                 kept the other way are not moved."
            )),
            "comments.keep_in_sync" => Some(n_!(
                "Copying a file or folder copies its comment too, moving or renaming \
                 it moves the comment, and deleting it (also to the trash) removes \
                 the comment. A comment of a replaced file is replaced; a skipped \
                 file keeps both. Not done into or out of archives. A comment that \
                 cannot be written is reported, the operation itself still succeeds."
            )),
            "comments.legacy_encoding" => Some(n_!(
                "descript.ion files of DOS and older Windows programs are not UTF-8. \
                 Automatic uses the Windows code page of the interface language. \
                 Files in UTF-8 are not affected. lcmd writes UTF-8 with a byte \
                 order mark."
            )),
            "archives.thumbnails" => Some(n_!(
                "In the Thumbnails view, shows previews of images inside archives and \
                 disk images (up to 32 MiB each; never for encrypted members). They \
                 are made in the background and kept in lcmd's own cache. Applies to \
                 folders shown from now on."
            )),
            "panels.sort_ignore_case" => Some(n_!(
                "Off: capitals come first. With the rules of your language, case then \
                 only orders names that are otherwise the same."
            )),
            "panels.sort_by_language" => Some(n_!(
                "Letters such as ł, å or ch stand where your language has them, as the \
                 sorting language of the system says. Off: by character code, so they \
                 follow z."
            )),
            "panels.git_status" => Some(n_!(
                "In a folder of a Git working tree, shows the branch in the status bar \
                 and fills the Git column (switch it on under View modes and columns). \
                 Needs git to be installed."
            )),
            "terminal.shell" => Some(n_!("Applies to terminals opened from now on.")),
            "terminal.command_line_output" => Some(n_!(
                "A command typed in the command line (Ctrl+E) runs in the terminal's \
                 shell, which stays hidden. When it finishes, the terminal can be shown \
                 with its output: never, only when the command failed (exit status other \
                 than 0), or always. Shells other than bash, zsh, fish and PowerShell do \
                 not report the exit status: then only \"Always\" shows the terminal."
            )),
            "terminal.color_scheme" => Some(n_!(
                "Always dark or always light keeps the terminal in that scheme even when \
                 the app uses the other one."
            )),
            "appearance.file_icon_theme" => Some(n_!(
                "Icons of files and folders. Icons the theme lacks come from the system theme."
            )),
            "appearance.windows_file_icons" => Some(n_!(
                "The icons Windows Explorer shows for each type of file, instead of the \
                 icon theme's. Turn it off to use the theme chosen above."
            )),
            "appearance.interface_icon_theme" => {
                Some(n_!("Icons of the toolbar, menus and buttons."))
            }
            "appearance.accent_color" => Some(n_!("Highlight color of buttons and selections.")),
            "appearance.skin" => Some(n_!(
                "The look of the window. Settings below that say \"From the skin\" follow it."
            )),
            "appearance.hide_inactive_cursor" => {
                Some(n_!("Only the active panel shows its current item."))
            }
            "general.space_action" => Some(n_!("Size only: Space never changes marks.")),
            "general.right_click" => Some(n_!(
                "Shift+right click always opens lcmd's menu, and so does a right click \
                 where the system has none, such as in archives and on servers."
            )),
            "general.notifications" => Some(n_!(
                "System: desktop notifications, with a button to show the result. \
                 Hints that only matter while you look at the window stay in it, and \
                 so does every message when the desktop has no notification service."
            )),
            "general.space_moves_cursor" => {
                Some(n_!("After Space, move the cursor to the next item. \
                 When off, the cursor stays in place. Insert always moves down."))
            }
            "viewer.open_in" => Some(n_!(
                "Applies the next time the viewer opens. Esc, F10 and Q close the viewer."
            )),
            "viewer.wrap_lines" => Some(n_!(
                "Text view only. When off, long lines scroll sideways (Left and Right). \
                 W toggles it in the viewer."
            )),
            "viewer.remember_view" => Some(n_!(
                "The view you choose in the viewer or the quick view is used again for files \
                 with the same extension. Each of the two remembers on its own."
            )),
            "viewer.highlight_syntax" => Some(n_!(
                "Colors keys, strings, comments and so on in configuration files, \
                 JSON, YAML, TOML, diffs and logs. Applies to the quick view at once and \
                 to the viewer when a file opens. S in the viewer chooses the syntax \
                 of one file."
            )),
            "viewer.highlight_limit_mib" => Some(n_!(
                "Bigger files are shown without colors, which keeps very large \
                 logs fast."
            )),
            "viewer.image_scale" => Some(n_!(
                "Fit to window shrinks a larger image so that all of it is visible \
                 (a small image stays at 100%). Original size shows it 1:1 and scrolls. \
                 The quick view follows at once; the viewer applies it the next time a \
                 file opens. F toggles it in the viewer."
            )),
            "network.ftp_builtin" => Some(n_!(
                "lcmd then connects to FTP servers itself. It asks before trusting a \
                 certificate the system does not know, resumes copies over several \
                 connections and uses passive mode only. Applies to connections made \
                 from now on."
            )),
            "network.sftp_builtin" => Some(n_!(
                "lcmd then connects to SFTP servers itself: it uses your SSH agent, the \
                 location's key file and the default keys in ~/.ssh, checks host keys \
                 against ~/.ssh/known_hosts and asks for passwords and passphrases. GVfs \
                 (the default) runs the system ssh with all of ~/.ssh/config. Applies to \
                 connections made from now on."
            )),
            "network.add_key_to_agent" => Some(n_!(
                "Ticks “Add the key to the SSH agent” when lcmd asks for the passphrase \
                 of an SSH key. Your last answer there is kept here."
            )),
            "network.agent_key_confirm" => Some(n_!(
                "The agent then asks before each use of the key; this needs an SSH \
                 askpass program"
            )),
            "network.credential_storage" => Some(n_!(
                "Automatic uses the system keyring and falls back to the settings file, \
                 encrypted, when no keyring answers. The encrypted file protects against \
                 casual reading, not against programs running as you. Changing this \
                 applies to passwords saved from now on."
            )),
            "tool_windows.preferences" => Some(n_!("Applies the next time Preferences opens.")),
            "tool_windows.multi_rename" => Some(n_!("Applies the next time multi-rename opens.")),
            "tool_windows.sync" => Some(n_!("Applies the next time folder synchronization opens.")),
            "search.open_in" => Some(n_!(
                "Applies the next time the search opens. Esc stops a running search, \
                 then closes it."
            )),
            "file_ops.admin_copy_owner" => Some(n_!(
                "Also applies to unpacked files. \"Ask\" asks once for the whole \
                 operation, and only when the owners differ. Moved files keep their \
                 owner."
            )),
            "file_ops.verify_after_copy" => Some(n_!(
                "After copying or moving data to another place, reads the source and \
                 the copy again and compares them; a difference is reported as an \
                 error for that file. This reads every file a second time, so \
                 copying takes noticeably longer. Initial state of \"Verify after \
                 copy\" in the Copy/Move dialog; also applies to drag and drop, paste \
                 and synchronize."
            )),
            "file_ops.follow_symlinks" => Some(n_!(
                "Off: a symbolic link is copied as a link. On: the file or folder it \
                 points to is copied instead (a link whose target is missing is \
                 reported, and a link to a folder that contains it is skipped). \
                 Initial state of \"Copy what symbolic links point to\" in the \
                 Copy/Move dialog; also applies to drag and drop and paste. A move \
                 within one file system keeps the link itself. A place that cannot \
                 hold links (a network place, cloud storage, FAT) asks what to do \
                 either way."
            )),
            _ => None,
        }
    }

    /// Where the application reads `key` (`file: function`), or `None` for a key
    /// that is not a Preferences setting. Documentation for developers; the
    /// table behind it is checked against the schema by a test.
    pub fn reader(key: &str) -> Option<&'static str> {
        SETTING_READERS
            .iter()
            .find(|(candidate, _)| *candidate == key)
            .map(|(_, reader)| *reader)
    }

    pub fn pages() -> &'static [SettingsPage] {
        SETTINGS_PAGES
    }

    pub fn visible_pages(
        capabilities: &Capabilities,
    ) -> impl Iterator<Item = &'static SettingsPage> {
        SETTINGS_PAGES
            .iter()
            .filter(move |page| page.visible_if.allows(capabilities))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, ConfigStore};

    #[test]
    fn accent_choices_match_the_known_accents() {
        let setting = SettingsSchema::pages()
            .iter()
            .flat_map(|page| page.settings)
            .find(|setting| setting.key == "appearance.accent_color")
            .unwrap();
        let SettingKind::Choice(choices) = setting.kind else {
            panic!("accent colour is a choice");
        };
        let values = choices.iter().map(|(value, _)| *value).collect::<Vec<_>>();
        assert_eq!(values[..2], ["skin", "system"]);
        assert_eq!(&values[2..], crate::config::ACCENT_COLORS);
        let without = Capabilities::default();
        let with = Capabilities {
            accent_colors: true,
            ..Capabilities::default()
        };
        assert!(!setting.visible_if.allows(&without));
        assert!(setting.visible_if.allows(&with));
    }

    #[test]
    fn right_click_is_a_setting_only_where_the_system_has_a_menu() {
        let setting = SettingsSchema::pages()
            .iter()
            .flat_map(|page| page.settings)
            .find(|setting| setting.key == "general.right_click")
            .unwrap();
        let without = Capabilities::default();
        let with = Capabilities {
            system_menu: true,
            ..Capabilities::default()
        };
        assert!(!setting.visible_if.allows(&without));
        assert!(setting.visible_if.allows(&with));
        let SettingKind::Choice(choices) = setting.kind else {
            panic!("a choice");
        };
        assert_eq!(
            choices.iter().map(|(value, _)| *value).collect::<Vec<_>>(),
            ["lcmd_with_system", "lcmd", "system"]
        );
    }

    #[test]
    fn native_input_is_offered_on_windows_only_and_the_log_everywhere() {
        let find = |key: &str| {
            SETTINGS_PAGES
                .iter()
                .flat_map(|page| page.settings)
                .find(|setting| setting.key == key)
                .unwrap()
        };
        let linux = Capabilities::default();
        let windows = Capabilities {
            windows_attrs: true,
            ..Capabilities::default()
        };
        let input = find("general.native_input");
        assert!(!input.visible_if.allows(&linux));
        assert!(input.visible_if.allows(&windows));
        let log = find("general.diagnostic_log");
        assert!(log.visible_if.allows(&linux) && log.visible_if.allows(&windows));
        for key in ["general.native_input", "general.diagnostic_log"] {
            assert!(SettingsSchema::description(key).is_some(), "{key}");
        }
    }

    #[test]
    fn thumbnail_size_setting_offers_exactly_the_known_steps() {
        let setting = SETTINGS_PAGES
            .iter()
            .flat_map(|page| page.settings)
            .find(|setting| setting.key == "appearance.thumbnail_size")
            .unwrap();
        let SettingKind::Steps(steps) = setting.kind else {
            panic!("thumbnail size is a list of steps");
        };
        let known: Vec<u64> = crate::THUMBNAIL_SIZES.into_iter().map(u64::from).collect();
        assert_eq!(steps, known);
        assert!(SettingsSchema::description("appearance.thumbnail_size").is_some());
    }

    #[test]
    fn delete_and_verify_settings_are_described() {
        let delete = SettingsSchema::description("general.confirm_delete").unwrap();
        assert!(delete.contains("Permanent deletion always asks"));
        assert!(SettingsSchema::description("file_ops.verify_after_copy").is_some());
        assert!(SettingsSchema::description("file_ops.native_copy").is_none());
    }

    #[test]
    fn every_conflict_policy_choice_is_understood() {
        let Some(SettingKind::Choice(choices)) = SETTINGS_PAGES
            .iter()
            .flat_map(|page| page.settings)
            .find(|setting| setting.key == "file_ops.conflict_policy")
            .map(|setting| setting.kind)
        else {
            panic!("conflict policy is a choice");
        };
        let mut seen = std::collections::BTreeSet::new();
        for (value, label) in choices {
            let policy = crate::ConflictPolicy::parse(value);
            assert_eq!(
                policy == crate::ConflictPolicy::Ask,
                *value == "ask",
                "choice {value} ({label}) is not recognised"
            );
            seen.insert(format!("{policy:?}"));
        }
        assert_eq!(
            seen.len(),
            choices.len(),
            "choices map to distinct policies"
        );
    }

    #[test]
    fn zip_name_encoding_choices_are_the_config_values() {
        let values: Vec<&str> = ZIP_NAME_ENCODINGS.iter().map(|(value, _)| *value).collect();
        assert_eq!(values.len(), crate::code_page::CodePage::ALL.len() + 1);
        for value in values {
            let parsed: crate::Config =
                toml::from_str(&format!("[archives]\nzip_name_encoding = \"{value}\"\n")).unwrap();
            assert_eq!(parsed.archives.zip_name_encoding.as_str(), value);
        }
    }

    #[test]
    fn comment_choices_are_the_config_values() {
        let values: Vec<&str> = LEGACY_ENCODINGS.iter().map(|(value, _)| *value).collect();
        let expected: Vec<&str> = crate::LegacyEncoding::ALL
            .iter()
            .map(|value| value.as_str())
            .collect();
        assert_eq!(values.len(), expected.len());
        for value in &expected {
            assert!(values.contains(value), "{value}");
        }
        for (value, _) in COMMENT_STORAGES {
            let parsed: crate::Config =
                toml::from_str(&format!("[comments]\nstorage = \"{value}\"\n")).unwrap();
            assert_eq!(parsed.comments.storage.as_str(), *value);
        }
    }

    #[test]
    fn comment_storage_is_offered_only_where_attributes_can_hold_comments() {
        let linux = Capabilities {
            xattr_comments: true,
            ..Capabilities::default()
        };
        let other = Capabilities::default();
        let offered = |capabilities: &Capabilities, key: &str| {
            SettingsSchema::visible_pages(capabilities)
                .flat_map(|page| page.settings)
                .any(|setting| setting.key == key && setting.visible_if.allows(capabilities))
        };
        assert!(offered(&linux, "comments.storage"));
        assert!(!offered(&other, "comments.storage"));
        assert!(offered(&other, "comments.legacy_encoding"));
    }

    #[test]
    fn every_setting_has_a_registered_reader() {
        let keys = SETTINGS_PAGES
            .iter()
            .flat_map(|page| page.settings)
            .map(|setting| setting.key)
            .collect::<std::collections::BTreeSet<_>>();
        let registered = SETTING_READERS
            .iter()
            .map(|(key, _)| *key)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            SETTING_READERS.len(),
            registered.len(),
            "duplicate key in SETTING_READERS"
        );
        for key in &keys {
            assert!(
                registered.contains(key),
                "setting {key} is not in SETTING_READERS: add where the application reads it"
            );
        }
        for key in &registered {
            assert!(
                keys.contains(key),
                "SETTING_READERS lists {key}, which is not in the Preferences schema"
            );
        }
        for (key, reader) in SETTING_READERS {
            assert!(!reader.is_empty(), "{key} has no reader description");
        }
    }

    #[test]
    fn removed_drive_bar_setting_is_not_offered_and_old_configs_load() {
        assert!(
            !SETTINGS_PAGES
                .iter()
                .flat_map(|page| page.settings)
                .any(|setting| setting.key == "appearance.show_drive_bar")
        );
        let config: Config =
            toml::from_str("[appearance]\nshow_drive_bar = false\nshow_toolbar = false\n").unwrap();
        assert!(!config.appearance.show_toolbar);
        assert_eq!(
            config.appearance.extra.get("show_drive_bar"),
            Some(&toml::Value::Boolean(false)),
            "the unknown key is kept, not an error"
        );
    }

    #[test]
    fn use_trash_buffer_and_parallel_jobs_are_described() {
        for key in [
            "general.use_trash",
            "file_ops.buffer_size_kib",
            "file_ops.max_parallel_jobs",
            "terminal.shell",
        ] {
            assert!(SettingsSchema::description(key).is_some(), "{key}");
        }
    }

    #[test]
    fn every_schema_key_resolves_in_config_store() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::open_at(directory.path()).unwrap();
        for setting in SETTINGS_PAGES.iter().flat_map(|page| page.settings) {
            assert!(
                store.get(setting.key).unwrap().is_some(),
                "schema key {} is missing from Config",
                setting.key
            );
        }
        assert!(Config::default().appearance.show_button_bar);
    }

    #[test]
    fn settings_and_shortcut_remaps_persist_to_toml() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut store = ConfigStore::open_at(&path).unwrap();
        store.set("appearance.show_button_bar", false).unwrap();
        store
            .set(
                "keymap.bindings",
                [("file.copy".to_owned(), vec!["F9".to_owned()])]
                    .into_iter()
                    .collect::<std::collections::BTreeMap<_, _>>(),
            )
            .unwrap();
        store.save().unwrap();

        let reopened = ConfigStore::open_at(path).unwrap();
        assert_eq!(
            reopened.get("appearance.show_button_bar").unwrap(),
            Some(toml::Value::Boolean(false))
        );
        assert_eq!(
            reopened.config().keymap.bindings.get("file.copy"),
            Some(&vec!["F9".to_owned()])
        );
    }

    #[test]
    fn capability_visibility_distinguishes_linux_windows_and_flatpak() {
        let linux = Capabilities {
            trash: true,
            unix_perms: true,
            archive_support: true,
            network_gvfs: true,
            gvfs_sftp: true,
            gvfs_ftp: true,
            terminal_embedded: true,
            ..Capabilities::default()
        };
        let windows = Capabilities {
            trash: true,
            windows_attrs: true,
            ..Capabilities::default()
        };
        let flatpak = Capabilities {
            trash: true,
            unix_perms: true,
            archive_support: true,
            network_gvfs: true,
            gvfs_sftp: true,
            gvfs_ftp: true,
            terminal_embedded: true,
            flatpak_sandbox: true,
            ..Capabilities::default()
        };
        let visible_ids = |capabilities: &Capabilities| {
            SettingsSchema::visible_pages(capabilities)
                .map(|page| page.id)
                .collect::<Vec<_>>()
        };
        assert!(visible_ids(&linux).contains(&"network"));
        assert!(visible_ids(&linux).contains(&"terminal"));
        assert!(visible_ids(&linux).contains(&"archives"));
        // Windows has the built-in SFTP client and cloud storage, and no GVfs
        // to choose instead.
        assert!(visible_ids(&windows).contains(&"network"));
        let shown = |key: &str, capabilities: &Capabilities| {
            NETWORK
                .iter()
                .any(|setting| setting.key == key && setting.visible_if.allows(capabilities))
        };
        assert!(shown("network.credential_storage", &windows));
        assert!(shown("network.connect_timeout_seconds", &windows));
        assert!(!shown("network.sftp_builtin", &windows));
        assert!(!shown("network.ftp_builtin", &windows));
        assert!(shown("network.sftp_builtin", &linux));
        assert!(shown("network.ftp_builtin", &linux));
        assert!(visible_ids(&windows).contains(&"terminal"));
        assert!(!visible_ids(&windows).contains(&"archives"));
        assert!(visible_ids(&flatpak).contains(&"network"));
        assert!(CapabilityRequirement::Flatpak.allows(&flatpak));
        assert!(!CapabilityRequirement::Flatpak.allows(&linux));
        for key in ["network.sftp_builtin", "network.ftp_builtin"] {
            assert!(shown(key, &flatpak), "{key}");
        }

        // Linux without GVfs: cloud storage and the built-in clients work, so
        // the page is there, without a choice that does not exist.
        let without_gvfs = Capabilities {
            trash: true,
            unix_perms: true,
            archive_support: true,
            ..Capabilities::default()
        };
        assert!(visible_ids(&without_gvfs).contains(&"network"));
        assert!(shown("network.connect_timeout_seconds", &without_gvfs));
        assert!(shown("network.credential_storage", &without_gvfs));
        assert!(!shown("network.sftp_builtin", &without_gvfs));
        assert!(!shown("network.ftp_builtin", &without_gvfs));

        // GVfs with the backend of one protocol only: a choice for that one.
        let ftp_only = Capabilities {
            network_gvfs: true,
            gvfs_ftp: true,
            ..without_gvfs.clone()
        };
        assert!(!shown("network.sftp_builtin", &ftp_only));
        assert!(shown("network.ftp_builtin", &ftp_only));
        let sftp_only = Capabilities {
            network_gvfs: true,
            gvfs_sftp: true,
            ..without_gvfs
        };
        assert!(shown("network.sftp_builtin", &sftp_only));
        assert!(!shown("network.ftp_builtin", &sftp_only));
    }

    #[test]
    fn terminal_settings_follow_vte_capability() {
        for (terminal_embedded, expected) in [
            (
                true,
                vec![
                    ("terminal.shell", SettingKind::TextOrChoice),
                    (
                        "terminal.color_scheme",
                        SettingKind::Choice(&[
                            ("follow", "Follow the app"),
                            ("dark", "Always dark"),
                            ("light", "Always light"),
                        ]),
                    ),
                    ("terminal.follow_active_directory", SettingKind::Toggle),
                    ("terminal.keep_command_line_focus", SettingKind::Toggle),
                    (
                        "terminal.command_line_output",
                        SettingKind::Choice(&[
                            ("never", "Don't show output"),
                            ("on_error", "Show output on error"),
                            ("always", "Always show output"),
                        ]),
                    ),
                ],
            ),
            (
                false,
                vec![
                    ("terminal.external_command", SettingKind::Text),
                    ("terminal.keep_command_line_focus", SettingKind::Toggle),
                ],
            ),
        ] {
            let capabilities = Capabilities {
                terminal_embedded,
                ..Capabilities::default()
            };
            let terminal = SettingsSchema::visible_pages(&capabilities)
                .find(|page| page.id == "terminal")
                .unwrap();
            let visible = terminal
                .settings
                .iter()
                .filter(|setting| setting.visible_if.allows(&capabilities))
                .map(|setting| (setting.key, setting.kind))
                .collect::<Vec<_>>();
            assert_eq!(visible, expected);
        }
    }
}
