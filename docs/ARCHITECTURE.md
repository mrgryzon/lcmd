# Architecture

lcmd is organized as a Cargo workspace. `lcmd-core` contains domain
logic and will remain independent of GTK and GLib; the base types it shares
live in `lcmd-vfs` and the archive, disc image and disk image readers in
`lcmd-formats`. `lcmd-gio` adapts GIO and GVfs services to core abstractions,
while `lcmd-app` owns the GTK/libadwaita application shell.

## Design

### Crates and the dependency rule

`lcmd-app → lcmd-gio → lcmd-core`, `lcmd-app → lcmd-cloud → lcmd-core`, and
`lcmd-app → lcmd-core`; `lcmd-core → lcmd-formats → lcmd-vfs` and
`lcmd-core → lcmd-vfs`. `lcmd-core`, `lcmd-formats` and `lcmd-vfs` must never
depend on GTK, GLib or GIO, and the two lower ones never on `lcmd-core`:
everything in them is testable without a display, and their asynchrony is threads
plus channels.

- **`lcmd-vfs`** (about 5,000 lines): the types every crate exchanges.
  `Location`, `Entry`, `VfsError` (with `PasswordError` and the other typed
  errors), the `Vfs` trait with `VfsCaps`, `CancelToken` and `FsInfo`, the
  property keys, the translation hooks (`gettext`, `n_!`; one catalog for every
  crate), units, `FileId`, time formatting, `Denial` (the refusal an operation
  policy gives, with the naming of file systems for its message), the data of a
  `VolumeDiagnosis`, the description of the local file system (`local`: mounts,
  traits) and secrets (`Password`). It also has `host_env` (the environment for
  programs lcmd starts from an AppImage), for all crates that start programs.
- **`lcmd-formats`** (about 120,000 lines): everything that parses untrusted
  bytes: `archive/` (`ArchiveVfs`, the `ArchiveFormat` trait and its
  `IndexBuilder`, ZIP, TAR, 7z, RAR through external tools, CUE, ISO 9660, UDF,
  FAT, exFAT and `vdisk/`: disk images, partition tables, file systems, volume
  managers, encrypted volumes), `image/` (which format a picture has, and the
  decoders of WebP, AVIF, JPEG XL, BMP and ICO, below), `code_page`, `time`
  (DOS and exFAT time fields),
  `links` (`symlink_target_safe`) and `ArchivesConfig`. `ArchiveFormat`,
  `ArchiveWriter` and `IndexBuilder` are here and not in `lcmd-vfs`: their
  signatures name the types of the readers (`vdisk::Extended`, the key caches of
  the encrypted volumes, …). One crate for all of it gives the code that reads
  untrusted bytes one set of lints and one place for fuzzing targets.
- **`lcmd-plugin-protocol`**, **`lcmd-plugin-host`**, **`lcmd-plugin`**: plugins,
  see "Plugins" below. The host depends on `lcmd-vfs` and the protocol and sits
  below `lcmd-formats`, so that archive types can come from plugins; the protocol
  depends on no lcmd crate and `lcmd-plugin` (for authors) only on the protocol.
- **`lcmd-core`**: the rest. It registers the formats in the `VfsRegistry`,
  applies the extraction checks of pack, unpack and test (`fileops/ops/archive/`),
  and re-exports the modules of the other two under their old paths
  (`lcmd_core::location`, `lcmd_core::vfs::archive`, `lcmd_core::code_page`), so
  the app and the adapters name only `lcmd_core`. `lcmd-gio` uses glib/gio but not GTK. `lcmd-cloud` (S3 and Azure
Blob through `object_store`, with its own Tokio runtime) uses neither, nor do `lcmd-sftp` and `lcmd-ftp`, the
built-in clients for SFTP and FTP ("Built-in SFTP", "Built-in FTP" below). Having the HTTPS client, `lcmd-cloud` also
sends the one request of the check for new releases on Windows (`releases`; what it asks and
what the answer means is in `lcmd-core/src/platform/updates.rs`). `xtask` holds developer and release commands (`cargo xtask …`).
`lcmd-helper` (the elevation helper binary, below) depends on `lcmd-core` only.
`lcmd-shellmenu` (the system's context menu on Windows, "System menu" below)
depends on no lcmd crate.

### Patterns

| Pattern | Where |
|---|---|
| MVU / Redux-like store | `lcmd-core/src/model/store/`: `update(&mut AppState, Msg) -> Vec<Effect>` is pure; `Store` owns `AppState` and publishes `StateChange`s. The GTK main thread is its only owner (`LcmdWindow::dispatch`). `Effect`s such as `LoadListing` and `CancelListing` are executed by `lcmd-app`. |
| Generations | Every listing request carries a generation; late worker results whose generation is not current are ignored. |
| Command registry | Every user action is a command ID (`file.copy`, `nav.up`, …). The catalog is in `lcmd-app/src/commands/command_surfaces.rs`, registered in a `CommandRegistry` (`lcmd-core/src/command`). Menus, toolbar, F-key bar, shortcuts, the command palette and the keyboard editor all use it, mapped to `win.<action>` GActions. Commands added while lcmd runs (`user.<id>`, later `plugin.<id>`) are the second source (`lcmd-core/src/model/command/dynamic.rs`, `lcmd-app/src/commands/dynamic_commands.rs`). |
| Strategy / trait objects | `Vfs` (`LocalVfs`, `ArchiveVfs` — RAR through the external tools in `lcmd-formats/src/rar.rs` —, `MemoryVfs`, `GioVfs`, `CloudVfs`) behind `VfsRegistry`; `PlatformServices` (basic Unix/Windows in core, `GioPlatform` in `lcmd-gio`). |
| Schema-driven UI | `SettingsSchema` (`lcmd-core/src/config/settings.rs`) declares pages, groups and items; `lcmd-app/src/settings/` renders them as a page over the panels, or a dialog of its own, bound to `Config` by dotted keys. Items can be hidden by platform `Capabilities`. |
| Repositories | `ConfigStore` and `SessionStore`: versioned TOML with migrations and atomic writes, under the XDG config/state dirs (overridable with `--config-dir`/`LCMD_CONFIG_DIR`, or switched to the `lcmd-data` folder beside the program by portable mode: `lcmd-core/src/config/portable.rs` decides once at start, the resolvers of `store.rs`, `session.rs`, `network/encrypted.rs` and `diagnostics` consult it after the option and the variable, and the app takes the thumbnail and archive-member temp folders from `portable::subdir`; every other temporary file that is not next to its target comes from `lcmd_vfs::temp`, whose folder `portable::init` sets to the per-process root of `fileops/open_temp.rs`; its `FolderCheck` accepts a folder that is not private only when a folder just made there shows that the file system ignores modes, and only the user can write to it; `temp::staging` leaves such a stick for files that must keep their modes, links and names). |
| Job engine | `JobManager` (`lcmd-core/src/fileops/jobs.rs`) runs operations on worker threads with cancel tokens, pause/resume, progress events and questions (conflict, error) answered by the UI. The job's thread carries a `JobScope` (`lcmd-vfs/src/job_scope.rs`): `Vfs` calls take no cancel token, so `GioVfs` finds it there, runs each call on a thread of its own (`lcmd-gio/src/blocking.rs`) and leaves it behind 2 s after a cancel; the changes left unfinished are reported as the job's errors. |
| Adapter | `EntryObject` (GObject) wraps an `Arc<Entry>`; GTK list models are only projections of core state. |

### Domain model

`Location` (`location.rs`) is an explicit enum, not a string: `Local(PathBuf)`
(may be non-UTF-8), `Archive { container, inner }` (nestable), `Remote { uri }`
(a GIO URI string, because GIO objects are not `Send`; `GioVfs` creates
`gio::File`s on the worker thread) and `Virtual { id }` (search results, branch
view). `Entry`/`Listing` (`entry.rs`) are what a `Vfs` streams, in batches.
`AppState → PanelState → TabState` (`model/state/`) holds per-tab location,
history, listing, sort, filter, view mode, marks and cursor.

**Layout of `lcmd-core/src/`.** `vfs/` (the registry and the backends that need
the rest of core: local files, memory, branch views, unsupported locations),
`network/`, `config/`, `script/`, `mask` and `pattern`; the base types
(`location`, `entry`, `error`, `property`, `i18n`, `plural`, `units`) and the
archive readers are re-exported from `lcmd-vfs` and `lcmd-formats`. The rest is grouped by area: `model/` (state, the `store` reducer,
session, sort order, commands and the panel-level helpers), `fileops/` (`ops`
with the copy, move, delete, mkdir and rename jobs and `ops/archive/` for
pack, unpack and test; `jobs`, `undo`, `trash`, `split`, `checksum`,
`comments`, `perms`, `policy`), `tools/` (search, sync, duplicates, disk usage,
diff, multi-rename, quick compare, viewer, metadata, Git) and
`platform/` (platform services, `elevate`, `launch`, `shells`, `fonts`,
`icon_themes`). `lib.rs` re-exports every module of the four area folders
under its old path (`lcmd_core::ops`, `crate::state`, …), so callers do not
need the area in the path.

### Concurrency

Blocking work (listing, operations, search, folder sizes, viewer indexing,
thumbnails) runs on worker threads. Results come back over `std::sync::mpsc`
channels drained on the GTK main loop and are dispatched as `Msg`s. Mount and
authentication operations that need the main loop go through the GIO adapter
with callbacks on the main thread.

### Several windows

The job queue, the undo journal and the dialog histories belong to the
application, not to a window. One `AppJobs` (`lcmd-app/src/operations/shared.rs`)
exists per `adw::Application`, found through a thread-local list of weak
references (the application is a plain `adw::Application`, and attaching data
to a GObject needs `unsafe`). It holds the `JobManager`, the file-system
registry, the table of jobs, the questions, reports and announcers keyed to jobs,
the undo journal and the rename log. Each window's `Operations` keeps only its
dialogs, its progress window and its own job-list widgets, and dereferences to
the shared `AppJobs`. One wake-up loop reads the queue's events and hands each to
the `Operations` of the window the job was started from (`Job::origin`, a weak
reference), or to the active main window when that window is closed, or to the
oldest open one. So questions, progress, toasts, notifications and screen-reader
announcements go over that window; every window's job list (the header popover)
shows all jobs; after a job ends every window reloads the panels that have no
file watcher (remote folders, archives, the roots of a synchronization). Tabs
of the trash are reloaded only when the trash has changed since they were read
(`Vfs::change_stamp`: the times of the trash directories' `info/`; where they
cannot be seen, after every job). Closing a window does not stop its jobs; closing the last one
cancels them as before. A question open over a window that is closed (libadwaita closes the dialog first, so the window's close request never arrives; `QuestionDialog::set_close_elsewhere` catches a close that is not Escape) is shown again over another main window and the job waits on the same reply; only with no other window is it answered "abort". The progress window of such a job is just closed.
Undo is one stack for the application: Ctrl+Z in any window reverses the newest
operation (the menu text follows in all windows). Settings are one store;
`apply_settings_update` applies a changed key in every main window.

What else assumed one main window, and what was done:

| Place | State |
|---|---|
| Job queue, job list, background-jobs popover, questions, progress, announcements | Shared / routed by origin window (above). |
| File-system registry (`build_registry`) | One per application; windows after the first use it (elevated mode and archive settings apply to the jobs of all windows). |
| `apply_settings_update` (settings live-apply, parallelism, shortcuts, theme) | Broadcast to every main window (`apply_settings_update_here` applies in one). |
| `application.active_window()` in the command line, activation and the D-Bus `FileManager1` service | Replaced by `application::main_window`: the active window if it is a main window, else the main window used last (`window::session_windows::last_active`), else any. A viewer window in front does not swallow `lcmd FOLDER`. |
| Notification actions (`app.notice`) | Fall back to a main window, not to whatever window is active. |
| Handlers connected per window to process-wide objects (`StyleManager` dark notify) | Connected once. |
| Dialog parents | Questions, progress and forms are parented to the window that owns the `Operations`; tool windows (viewer, search, synchronize) keep the window that opened them. |
| Session (`application.rs`: one `SessionStore`, one window captured at shutdown) | The file holds a list of windows (below). |
| Dialog histories: copy, unpack, pack (`AppJobs`), `pattern_history` (was in each window's `Controller`) | All in `AppJobs`, so every window sees the same lists; the shutdown code saves them once, from the window used last. |
| `layout` and `view_modes` written to the configuration at shutdown | Come from the window used last (`session_windows::last_used`). |
| Command line and D-Bus handlers | `application::open_request`: a request opens in the last active main window (tabs), or with `--new-window` in a new one. |
| `multi_rename::CURRENT` | A list of the open tools (one per window, window or inline page); "Undo last multi-rename" refreshes all of them. |
| `net_locations::OPEN`/`MANAGER` | One manager per window (a list keyed by window): the dialog opens over the window that asked. |
| Command palette `ACTIVE` | One palette per window (the overlay belongs to its window). |
| `open_with::OPEN_CHOOSER` | Exists only for tests (the dialog itself is parented to the window that asked); unchanged. |
| Duplicates `LAST` (the last options) | Application-wide on purpose, like the histories. |
| `branch_view::BRANCHES` | Process-wide on purpose: branch listings are registered in the shared registry under a unique `branch-N` id, and a panel of any window may show one. |
| `viewer_integration::WINDOW_SESSIONS` | Already a list of every viewer window, used to refresh them all after a setting change. |
| Password and certificate prompts of a job | Move to another main window when theirs is closed, like questions; cancelled when there is none (below). |

### Windows and the session

`LcmdWindow::new` works for any number of windows; `application::build_window`
makes one (the configuration store is shared, so is `AppJobs`) and
`window::new_window::open` opens a new one next to an existing one: the command
"New window" (`app.new-window`, Ctrl+N) and `lcmd --new-window`.

The session file (`lcmd-core/src/model/session.rs`, version 2) is a `Session`
with a list of `WindowSession`s (geometry, the two panels with their tabs, the
active side) and `last_window`, the one to restore by default; the dialog
histories, the multi-rename divider and the recent locations are in the
`Session` itself and are written once. A version 1 file (one window at the
top level) is read into a list of one window (`Session::migrate`). At the end of
a run `session_windows::record_quit` captures the windows still open
(`capture_window`, which starts from the window's `session_base`, so fields of
later versions survive) and hands them to `Session::record_quit`, with the
state of the window closed last, kept by `session_windows` whenever a window
closes (also while others remain: nothing is written then, so closing a window
never changes what is saved of the others). The same record is written while
lcmd runs (`window/session_autosave.rs`): a change arms a one-shot timer of 5
minutes; the session is taken on the main thread
(`SessionStore::prepare_save`, about 100 ms in a debug build with 100,000
marks) and serialized and written on a thread, one write at a time and never an
older one after a newer one. The Quit command
(`window/quit.rs`) therefore ends the application with the main windows still
open. A quit with several windows open
counts the one used last as closed last. `Session::restore_set(all)` says which
windows a start opens: the last closed one, or all with
`general.restore_all_windows`; the first of them gets the command-line
locations and the focus. The layout of the panels and the view modes
are settings of the whole application; they are saved from the window used last.

A password or certificate prompt (`archives/archive_password.rs`,
`archives/efs_certificate.rs`) is an `adw::Dialog`, not a `QuestionDialog`.
`dialogs/take_over.rs` makes it ask `Operations::window_closing` before it
closes for any reason but Escape or its own buttons (which use `force_close`);
`move_questions` then shows the question again over another main window, marks
the old dialog as moved so that its closing sends no answer, and the job keeps
waiting on the same reply channel. With no other window the dialog closes and
the job is cancelled, as before.

### UI definition: static and dynamic layers

- **Static**: Blueprint files `crates/lcmd-app/ui/*.blp` compile to
  `ui/generated/*.ui`, which are committed and embedded through the GResource
  (`build.rs` only compiles the resource, so builds do not need
  blueprint-compiler). They hold the window skeleton, the panel skeleton,
  menus and fixed dialogs. `cargo xtask ui` regenerates; `cargo xtask
  ui-check` fails when the committed files are stale.
- **Dynamic**: built from data in Rust: the file panel (view modes from
  config: Full/Custom `ColumnView`, Brief and Thumbnails `GridView`, Miller columns = the Full list between
  a parent and a preview column), the
  settings dialog (from `SettingsSchema`), the window layout
  (`LayoutController`), toolbar and F-key bar (command lists from config),
  context menus and the Places list.

### Selection semantics

The panel cursor is a `gtk::SingleSelection`; marks are a separate `MarkSet`
in core rendered with the `.marked` CSS class. This keeps Total Commander
marking semantics (Insert/Space, masks, invert) independent of GTK
multi-selection; do not use `MultiSelection` for marks.

### Panel keys follow the active panel

The keys that drive a panel act on the **active panel** of the core state,
never on "the panel that contains the GTK focus widget": GTK moves the focus by
itself when the focused widget goes away (a button that hides itself, a tab
page that is replaced) and may park it on the `GtkPaned` between the panels or
on a scrolled window from where the arrows walk into the other panel. Window
shortcuts (Up, Down, Enter, Space, Backspace…) act on `window.active()`; the
keys GTK would otherwise keep (Left and Right, the keys of the error and
diagnosis pages) go through one window-level capture controller,
`panel/key_routing.rs`, which runs before the shortcut controller
(`replace_shortcut_controller` adds it again after each new one; GTK runs a
widget's controllers last added first); a shortcut the user binds to Left or
Right still wins. A short, explicit list keeps its own
keys: in-window dialogs, the open main menu, inline tool pages, the terminal
and full-window shell, the Quick View, text fields and text views, open
popovers and menus. A focus guard in the same module returns the focus to the
active panel's list whenever GTK parks it on a `GtkPaned` or on the scrolled
window around a panel list, so the focus ring is where the keys act. Do not
add per-widget arrow handlers in the panels; extend the router or its list.

### UI guidelines

The look follows the GNOME HIG and libadwaita, not a Total Commander clone:

- `AdwApplicationWindow` + `AdwToolbarView` + header bar; the main menu is a
  hamburger menu (optionally a classic menu bar).
- Per panel: path bar (breadcrumbs; Ctrl+L edits with completion), Places
  button, tab bar (hidden with one tab), file list, status bar ("3 of 22
  files … free").
- No hard-coded colours (but what a skin gives): only Adwaita named colours (`@accent_bg_color`,
  `@error_color`, …), so light, dark and high-contrast themes work. The
  active panel is highlighted; marked entries use a CSS class.
- Dialogs follow the guideline "Window types and layout" in
  [UI.md](UI.md): questions use `QuestionDialog` (`dialogs/question_dialog.rs`, an
  `AdwDialog` with the API of `AdwAlertDialog`, answers in one horizontal row
  at the bottom, never narrower than a form), forms use `AdwDialog` with the
  widths and `button_row()` of `dialogs/dialog_defaults.rs` (`destructive-action` for
  delete, `suggested-action` for the default), `AdwToastOverlay` for
  non-blocking messages, `AdwPreferencesGroup` rows for settings (Preferences is
  a page over the panels or a dialog of its own). Do not use
  `AdwAlertDialog` (vertical answers with more than two responses, even with `prefer-wide-layout`, and no control over its width). Sentence-style
  titles, tooltips on icon buttons, symbolic icons, no icons in menus.
- Every themed icon is kept by `appearance/kept_icons.rs`, or a race in GTK's icon
  cache can crash the app: a new icon name goes into its lists (tests fail
  otherwise), any other `GIcon` is shown with `kept_icons::show`.
- Few buttons in a dialog: aim for three (cancel, the safe answer, the action),
  never more than four, all on one row also with long translations. Variants of
  one action (overwrite always, if newer, if larger, …) are a choice, not
  buttons: a labelled drop-down, or radio buttons for two or three of them. One
  button carries the choice out and is named after it ("Overwrite if newer"),
  so that it is clear what a click does. The safe answer stays the default
  button; fields that only one choice needs are active only with it.
- Few questions: do not ask when a sensible default is safe (nothing lost,
  nothing trusted, easy to undo); do it and say so in a toast where it matters.
  Ask for things that belong together in one dialog, not in one after the other.
  A question that comes back offers "Always use this answer and don't ask
  again", and Preferences lists the kept answer so that it can be taken back.
  Security warnings, such as a changed host key, never offer it.
  By default lcmd always asks before it copies, moves or deletes, like Total
  Commander; only the user switches such a question off.
- Keyboard first: every action has a command and a configurable shortcut,
  focus is always visible, tab order follows the visual order, widgets have
  accessible labels. Defaults are Total Commander-like with GNOME conflicts
  resolved (F10 opens the main menu, Ctrl+Q is quick view, quit is
  Ctrl+Shift+Q/Alt+F4).
- Minimum system libraries are GTK 4.18, libadwaita 1.7 and VTE 0.80 (crate
  features `v4_18`/`v1_7`/`v0_80`: Debian 13, on which the AppImage, tarball
  and .deb are built). Newer APIs need a feature gate and a fallback.

### Skins

`lcmd-core/src/appearance/skin/` reads and resolves skins without GTK:
`parse` (`skin.toml`; a mistake drops one part, with a message), `sanitize`
(`skin.css`: no `@import`, no `url()` outside the folder; accepted paths are
rewritten to resolved `file:` URIs), `load` (names, `base` chains with loop and
depth checks, size limits), `palette` (derived named colours and the contrast
correction), `css` (the generated style sheet) and `effective` (the settings'
"From the skin" resolved). The desktop's look comes from a `DesktopLook`
provider; built-in skins are data in `BUILTINS` (their `skin.toml` and
`skin.css` compiled in from `lcmd-app/resources/skins/<id>/`, their names
marked for translation; the ids are stored in the settings), with their
pictures and icons
in the GResource under `Builtin::resources` (read through the `Resources`
trait; the tests have one of their own, `resources/test-skin.gresource.xml`,
not linked into the program).

Pictures and icons are untrusted input. `picture` tells the kind by content and
reads the size from the PNG or JPEG header (the JPEG marker walk follows
libjpeg, fill bytes included) before anything decodes; `svg` reads the XML
strictly and refuses DOCTYPEs, processing instructions, other encodings,
references and `url()`s that leave the document (`data:` too), scripts,
embedded pictures, markers and CSS escapes, so that nothing depends on what
librsvg or GTK's renderer would follow; `load` applies them to `[images]`,
`icons/` (`icons`) and the files `skin.css` loads. `veil` computes from the
lightest and darkest 4 x 4 areas of a picture the weakest veil under which
text reaches 4.5:1.

In the app, `skin_pictures` decodes each picture once, scales it to at most
2560 px and puts it into the generated sheet as a `data:` URI (what was checked
is what is drawn; an SVG has no base to load from), with the veil, the colour
of marked names that reads on it (given to `effective` as the mark colour) and
the button text colour. A file list picture placed as `cover` is the exception:
the sheet only paints the color under it, and `cover_picture` (the widget
behind each panel's lists, class `lcmd-file-list`) draws it from a texture of
exactly its size in device pixels, scaled and veiled once on a worker
(`cover::scale_to_cover`) and again after the size has stayed for 150 ms; a
CSS background would be resampled in every frame, up to 10 ms of it with the
cairo renderer. Until the texture is there, the whole picture is drawn scaled
by the renderer. A `skin.css` with rules for `.lcmd-file-list` keeps the CSS
background, so that it can still override it. GTK's `border-image` draws no middle, so the part of a
button picture inside the edges is its background, sized with `calc()`. The
widget behind a panel's lists has the class `lcmd-file-list`, the toolbar `lcmd-toolbar`
and the function-key bar `lcmd-function-keys`. `skin_icons` writes the checked
icons as two themes with an `index.theme` of its own (they differ in
`Inherits`) under `$XDG_RUNTIME_DIR/lcmd-skin-icons-<pid>/`, named by a hash of
their content, so that a change is a new theme (on Windows, where that folder
is the internet cache, a start removes those of runs that have ended);
`effective` names them for the
icon theme settings left at "From the skin". High contrast leaves all of this
out.

`skin/desktop/` implements it for an injected `Environment` (the variables,
home and XDG folders, runtime folder; in the Flatpak the host's `HOST_XDG_*`
or home folders), so that tests never read the real home. `detect` chooses:
`XDG_CURRENT_DESKTOP` with `KDE` is Plasma, with `GNOME` nothing, else
Dux (DankMaterialShell) when it runs and its colour file is readable. `kde` and
`dms` are pure functions from file contents to a `Skin` and messages. A
desktop's `Skin` also sets `preferred` (light or dark when the system states no
preference, applied as `PreferLight`/`PreferDark`), `silent` (contrast
corrections without a message) and `rules` (fixed CSS of lcmd's own, appended
to the generated sheet while the skin has colours). Facts about the shell's
files, from its sources (December 2026): since 2.0 its folders are named `dms`
(`DankMaterialShell` before, left as a link to the new one); `dms-colors.json`
and `dms-typography.json` are in `$XDG_CACHE_HOME/dms`; its socket is
`$XDG_RUNTIME_DIR/dms-<pid>.sock` (`danklinux-<pid>.sock` before 2.0); it
writes `$XDG_CONFIG_HOME/niri/dms/layout.kdl`; with "sync mode with portal"
it sets the GNOME `color-scheme` to `prefer-dark` or `default` with its mode;
it sets no GTK font.

On Windows the environment also holds a `windows::Registry` (the real one only
there, read with `windows-registry`; tests inject their own), which makes
`detect` choose Windows. `windows::skin` is a pure function of the accent
palette and the build number: the accent shades WinUI uses in light and dark,
and from build 22000 the fonts, the corner radius and the icons:
`windows::ICONS` names the folder of the program's resources with Microsoft's
Fluent icons under the names of the Adwaita ones (`resources/fluent`, its
README maps them), which the desktop's layer of a skin reads like a built-in
skin's `icons/`, so that the same checks, themes and overrides apply; on every
system they are part of the program. A skin above it that names an interface
icon theme drops them. Its `Watched::Activation`
says that there is nothing to watch: the app reads it again when a window
becomes active and on `AdwStyleManager`'s signals, and applies only what
differs. A skin laid over a desktop's look that gives its own accent drops the
desktop's text colours that went with the old one.

The app (`InstalledLook`) takes nothing from Windows in high contrast and
drops fonts and icon themes that are not installed. On Windows `skins.rs` also
turns a skin's generic "Monospace", which is Courier New there, into Cascadia
Mono or Consolas.

`lcmd-app/src/appearance/skins.rs` applies it. While a skin changes the style,
the providers are, above `GTK_STYLE_PROVIDER_PRIORITY_USER` (a user's
`gtk.css` may set colours): the generated sheet, `skin.css`,
`resources/state.css` (rules that show a state; with a `skin.css` also
`skin_guard.css`; with a skin's button pictures also a focus outline drawn
inside them), then the providers of the user's own settings
(`skins::priority`). Plain Adwaita installs none of the first two and leaves
every priority as it is without skins. A new rule that shows a state or makes
something work belongs in `state.css`, a look in `style.css`. Code that reads a
named colour once registers with `skins::on_change`. The folders of a custom
skin and the desktop's files (`Watched`) are watched with `gio::FileMonitor`,
debounced; for a file whose folder is missing, the nearest folder that exists
is watched (GIO polls for missing ones). Nothing is watched with "Adwaita".

### Large directories

Listing is batched, list stores are updated incrementally (file watching
sends deltas, not reloads), sorting happens in core (no `GtkSorter` on the UI
thread), and expensive fields (content type, thumbnails, folder sizes) are
filled lazily. Views are virtualized; the 100k-entry scrolling smoke tests
guard this. How a big folder is kept fast (chunks merged into the sorted
listing, renders of a loading folder spaced out, row objects changed in place,
no per-cursor-move work proportional to the folder) and how to measure it are in
[PERFORMANCE.md](PERFORMANCE.md).

**Order of names.** `lcmd_core::name_order::NameOrder` compares names wherever
people read a list of them: case ignored or not, and the collation of a
language (`icu_collator` with its compiled CLDR data) or none. A `SortSpec`
carries it (not saved with a tab), so sorts, merges of chunks, deltas and the
panel's diff compare alike; `Msg::SetNameOrder` follows the settings. Lists
without a `SortSpec` use `NameOrder::current()`. Sorting makes one key per
entry (the collation key, or the folded name). Names the collation finds equal
are ordered by their bytes, so the order is total and does not depend on the
order of arrival. The locale is `LC_ALL`, `LC_COLLATE`, `LANG` (the regional
format on Windows, `platform::locale`), not the language of the texts. Orders
that are not read by people stay plain: pairing in Synchronize and comparison,
scans, checksum files. The decimal separator of the number locale is applied
where numbers are written for people (`units::localize_decimal`); files,
scripts and exports use `SizeFormat::format_plain`.

**Deltas.** `Msg::ListingDelta` removes what changed in one pass and merges
the new entries into the sorted listing (`apply_delta`); an entry reported as
it was keeps its `Arc`. Only the sorts that depend on more than the entries
(Git, comment, owner, custom columns) sort everything again. The panel then
(`PanelView::render_delta`) compares the entries it shows with the new ones by
pointer, works on the rows that differ and splices those ranges (at most about
200; closer ones are joined beyond that). Row objects of a very large removal
are released in idle callbacks.

A watcher can lose changes (the queue of inotify or the buffer of
`ReadDirectoryChangesW` overflows) and a job on Windows closes watchers for its
duration: `Msg::WatchChanged` then says `rescan`. The folder is read again on a
worker thread and `listing_changes` reduces it to a delta against the entries on
show. Rescans that arrive meanwhile are joined into the next one, and a slow one
is followed by a rest. The watchers of the parent and of the folders above never
ask for a rescan.

**Listing cache.** `AppState::listing_cache` (`lcmd-core/src/model/state/listing_cache.rs`)
is a bounded LRU (32 folders, 200,000 entries in all) of completed listings of
`Location::Local` folders, sharing the entries by `Arc`. A tab stores its
listing (with its sort and cursor) when it leaves a folder, is closed, or
finishes a read (`ListingDone`); a failed read drops the entry, and the tab keeps
none of what arrived before the failure. `navigate_tab`
(not for a refresh of the folder shown, but for a new tab of it) fills the tab
from the cache: the cached entries are shown at once (re-sorted when the sort
differs), the state is `Loading` as usual and the effect `LoadListing` starts
the fresh read, whose chunks wait in `TabState::fresh` (`FreshRead`; a chunk
renders nothing). At `ListingDone` they replace the shown entries in one step
(marks pruned, cursor kept). The listing generation does not change, so the
panel keeps its `EntryObject`s and splices only the rows that differ. Watcher
deltas are ignored until the read is done, as for any read (the fresh read
sees them). Archives, remote, cloud and virtual views are never cached.

**View memory.** `TabState::view_memory` (`model/state/view_memory.rs`) keeps, per
tab, the view of the folder the tab left last and of the folders it descended
through to the folder on show (up to 64 levels, a ZIP's root is a level), so
that going up level after level restores each of them; arriving anywhere
forgets the views that are neither (`leave` takes the destination) (the cursor entry,
stored by `navigate_tab` when the tab leaves a loaded folder and used when the
navigation names no cursor, and the first visible row, `Msg::RememberViewTop`,
sent by the panel when it stops showing a folder: entry key plus index, the
index when the entry is gone). Any other folder, even one visited before, opens as a never visited one.
Back and Forward use the history instead: every `NavHistory` entry carries the
view the tab had when it left that place (the top row reaches the entry the
same way), announced to the memory as an arrival that wins over the view
left in the memory, so any number of steps land where the user was. When the folder is
shown again the panel resolves the row against
the listing (cached, or complete) and puts it at the top, aligned to a whole
row, once the list is laid out (`try_restore_top`); it replaces the reveal of
the cursor, which would scroll it to an edge. Full view only.

### File systems: capabilities, traits and properties

Every backend describes itself with an `FsInfo` (`lcmd-vfs/src/info.rs`),
returned per location by `Vfs::info(&Location)` (default: `FsInfo::basic`
built from `capabilities()`) and by `VfsRegistry::info`:

- `kind`: a stable `FsKind` id (`local`, `memory`, `branch`; later
  `archive/zip`, `gvfs/sftp`, `s3`; the part before `/` is the family) and a
  user-facing `label` ("Local file system", "ZIP archive").
- `caps`: `VfsCaps` (u32): `READ`, `WRITE`, `CREATE_DIR`, `REMOVE`, `RENAME`
  (same directory), `MOVE` (across directories without copying), `SYMLINK`,
  `HARDLINK`, `TRASH`, `TRASH_BIN` (the location is the trash itself), `WATCH`, `PERMISSIONS`, `OWNERSHIP`, `SET_TIMES`,
  `SET_ATTRIBUTES`, `SEEK` (cheap random access), `LOCAL_PATH` (native paths
  for external tools, the terminal and default apps), `SERVER_SIDE_COPY`.
  `info(location).caps` is a subset of `capabilities()`; it may be narrower
  for a location (a read-only mount).
- `traits`: `FsTraits` — case sensitivity, path style (POSIX, Windows, URI,
  object key), `NameRules` (max length in bytes or UTF-16 units, forbidden
  and control characters, reserved names such as `CON`, trailing dot/space;
  `NameRules::validate` returns a typed `NameProblem`), directory model (real
  or emulated prefixes), hidden model, permission model, mtime resolution and
  max file size. `FsTraits::posix()` and `FsTraits::windows()` are the
  presets; `LocalVfs` picks one per platform.
  On Linux `LocalVfs::info` refines this per path from the mount containing it
  (`vfs/local/mounts.rs`: `/proc/self/mountinfo`, longest mount-point prefix,
  table cached for 2 s): a read-only mount (`ro` per mount or super-block) or a
  read-only medium (ISO 9660, UDF, `SquashFS`) removes the mutating capabilities
  and sets `read_only`; FAT/exFAT get Windows name rules, case-insensitive
  names, coarse times, the 4 GiB limit (FAT) and no permissions or links; NTFS
  (`ntfs`, `ntfs3`, `fuseblk`) keeps case sensitivity but uses Windows name
  rules; CIFS is case-insensitive with Windows names and has no permissions
  unless its super-block options include `unix`, `posix`, `cifsacl` or
  `modefromsid`; below the GVfs FUSE mount (`fuse.gvfsd-fuse`) the SMB, AFP,
  WebDAV, FTP, MTP, camera and cloud locations have no permissions either.
  Where a file system has no permissions (`PermissionModel::None`),
  `LocalVfs::read_dir`/`stat` and `GioVfs` (by scheme) drop the made-up mode,
  owner and group of entries (`LocalVfs::keeps_unix_modes`), so the panel,
  the properties and copies never see them, and `launch::detect` finds no
  programs there. The label names the type
  ("Local file system (vfat)"). On Windows `vfs/local/volumes.rs` asks the
  path's volume for its file system (`GetVolumeInformationW` through
  `winsafe`, on a probe thread with a bounded wait, cached for 2 s; network
  drives and UNC paths are not asked) and narrows FAT, FAT32 and exFAT with
  the same table (`vfs/local/types.rs`); paths, hidden files and attributes
  stay as `FsTraits::windows()` has them.
- `read_only`: `Some(ReadOnlyReason)` (format, mount, permission, backend)
  when nothing at the location can be modified.
- `properties`: descriptors of the extra properties its entries carry.

**Properties** (`lcmd-vfs/src/property.rs`) are typed values
(`PropertyValue`: bool, int, uint, size, time, text, Unix mode, Windows-style
attributes; total order for sorting, default `display()`) under dotted
`PropertyKey`s. `Entry::property(key)` answers the standard catalogue
(`property::standard()`: `name`, `ext`, `size`, `modified`, `created`,
`accessed`, `kind`, `content_type`, `link.*`, `hidden`, `readonly`,
`unix.*`, `win.*`) from the fixed `Entry` fields — normalising Unix and
Windows conventions (`hidden`/`readonly` combine the flags with the Windows
attributes) — and everything else from `Entry::extra`, an immutable
`Properties` set that costs nothing when empty and one `Arc` otherwise.
`LocalVfs` fills `accessed` and `unix.allocated/ctime/dev/inode/nlink` from
metadata it already read (`unix.allocated` is `st_blocks * 512`; there is no
Windows equivalent yet, so disk usage falls back to apparent sizes there). Namespaces: none and `link.`/`unix.`/`win.` are standard;
`archive.*`, `gvfs.*`, `s3.*`, `azure.*` and `app.*` (virtual file systems of
app features) are reserved for their backends (`property::RESERVED_NAMESPACES`).

**A new backend** (archive format, cloud store, app virtual FS) implements
`Vfs`, returns an `FsInfo` with its own `FsKind`, label, caps, traits
(e.g. `PathStyle::ObjectKey` + `DirectoryModel::Emulated` for object stores,
2 s mtime resolution for ZIP) and the descriptors of the keys it puts into
`Entry::extra`, all in its namespace. The VFS conformance suite
(`lcmd-core/tests/support/vfs_conformance.rs`) checks that `info()` agrees
with `capabilities()` and that every extra key is standard or declared.
`BranchVfs` reports kind `branch`, read-only, with the wrapped file system's
traits and properties; `MemoryVfs` is a read-only virtual folder whose entries
keep their sources' locations and properties.

`GioVfs` (`lcmd-gio/src/info.rs`) reports kind `gvfs/<scheme>` (`gvfs/smb`,
`gvfs/sftp`, `gvfs/ftp`, `gvfs/dav(s)`, `gvfs/afp`, `gvfs/file`) with a label
and traits per scheme (SMB: case-insensitive preserving, Windows name rules,
no POSIX permissions; SFTP: POSIX; FTP/WebDAV: no permissions; HTTP:
read-only; times 1 s because GIO reports whole seconds). `info()` also runs
`query_filesystem_info`; `filesystem::readonly` gives
`ReadOnlyReason::Mount` and removes the mutating capabilities. The query can
block on the network, so call `info()` from a worker: it is bounded to 4 s,
cached per scheme + host (+ share for SMB/WebDAV) for 60 s (10 s after a
failure; at most 32 mounts) and falls back to the scheme defaults on error.
Entries carry, from the attributes of the listing query itself, `accessed`,
`unix.ctime` (only with Unix attributes) and the reserved `gvfs.*` keys
`owner`, `group`, `etag`, `display_name` (only when it differs from the name)
and `can_read/can_write/can_delete/can_rename/can_trash` (per-entry access;
`TRASH` is never a location capability because it is only known per entry).
`SERVER_SIDE_COPY` is not claimed for any scheme. Real network backends are
not covered by automated tests (only `file://` locations through GIO).

**Administrator rights** (app `elevate/`; `lcmd_core::elevate`,
`lcmd_gio::admin`). `elevate::backend()` chooses once between three ways
(`Backend`; the pure `choose` is unit tested): `Helper` (Linux with `pkexec` and
the helper program found by `find_helper`: next to the executable, in
`<prefix>/libexec`, or `/usr/libexec/lcmd-helper`; not in Flatpak, not in the
AppImage, not on Windows), else `GvfsAdmin` (the per-location mode below), else
`None`; lcmd running as root has no backend (`running_as_administrator`) and
shows its banner permanently.

*Helper backend, the app-wide administrator mode.* `elevate::enter` runs
`spawn_helper(pkexec, [helper])` on a worker thread (`gio::spawn_blocking`: it
blocks while polkit asks), wraps the connection in a `HelperVfs` (`native_copy`
from `file_ops.native_copy`) and installs it with `registry().elevate(…)`; the
window then reloads every tab of both panels (`refresh_all_tabs`) and reveals
the `AdwBanner` `elevation_banner` of `window.blp` (button: `leave_mode`, which
calls `unelevate()`, reloads, and lets the helper end when the last `Arc` of it
is dropped; the connection's reader thread reaps the child). A cancelled or
failed authentication and a helper that does not start are a toast
(`HelperError` text), nothing else changes. `watch`
registers `HelperConnection::on_closed` (called once from the reader thread when
the helper's output ends, or at once if it has ended) and forwards it to the main
loop with `MainContext::invoke`: a dead helper means `drop_dead_elevation()`, a
reload and a toast, with no timer while the helper is fine. The mode lives in the
window's registry only: sessions hold plain `Local` locations. While elevated
the folder watcher is not started for local folders (`Effect::LoadListing`
checks `registry.is_elevated()`, the `WATCH` capability is missing) and the
job-finished handler reloads local panels as it does for object stores; the
`LocalVfs` call sites of the app (folder size in `viewer/metadata_view.rs`, search
hits, `folder_entry`, refreshing search results, multi-rename) use
`registry().local()`. Commands refused by `DenialCode::Elevated` are greyed out
with the reason by the existing policy UI. Open with an application, the
terminal and external programs run as the user.

*GVfs backend (the fallback).* A local location is opened again as `Remote { uri:
"admin:///<path>" }` (inside an archive, the outermost container is replaced),
served by `GioVfs` like any GVfs scheme (`gvfs/admin`, POSIX traits). The app
mounts `admin:///` and GVfs asks polkit. The URI
is built by GLib (`gio::File::for_path(p).uri()`, scheme swapped), never by
string concatenation. `ArchiveVfs` reads archive files that are `Remote`
locations through the backend the registry routes them to (`RemoteFiles`, a
weak reference to the routes; fingerprint from `stat` size and time); such
archives and disk images are read-only (`ReadOnlyReason::Image`). Listing
failures carry `denied` (`VfsError::is_permission_denied`), which decides the
"Permission denied" title and the offer.

**Elevation helper** (`lcmd_core::elevate::helper`, binary `crates/lcmd-helper`):
the app-wide administrator mode (the per-panel `admin:` locations remain as the
fallback where the helper cannot run, see "Administrator rights"). Local file operations with administrator rights run in `lcmd-helper`, a
small process without GTK, GLib, scripting or archive parsers, started through
`pkexec` (polkit asks for the password); the GUI never runs as root.
- *Protocol* (`helper/protocol.rs`): frames of two little-endian `u32` lengths,
  a JSON header (`RequestFrame`/`ResponseFrame`: id + versioned
  `Request`/`Response` enum) and a binary payload (file data only); lengths
  checked against 4 MiB limits before allocating. Names and paths travel as
  `WireName` (UTF-8, base64 bytes on Unix, UTF-16 units on Windows). Errors map
  back to the same `VfsError` variants (`WireError`); I/O errors carry the OS
  code so the message is built in the client's language. Handshake
  `Hello { version }` first; any other version is refused.
- *Server* (`helper/server.rs`, `serve(Read, Write)`): the requests are the
  `LocalVfs` operations (info, streamed `read_dir`, stat, read/seek and write
  handles, create, remove, `remove_tree`, rename, a rename that never replaces
  (`RenameNew`, since protocol version 9), `set_modified`), `CopyFile`
  (temporary file next to the target, `ops::native_copy` reflink then
  `copy_file_range` or a read/write loop, modification time kept, renamed over
  the target), `CountAttributes`/`ChangeAttributes` (`perms::apply_native`, the
  same walk as the permissions job; failures travel as step + OS error),
  `CreateSymlink`, `HardLink`, `SetPermissions` and `Cancel`. `CopyFile`
  sends non-final `Copied(bytes)` progress at most every 100 ms
  (`COPY_PROGRESS_INTERVAL`); after a failed reflink or `copy_file_range`
  both files are rewound before the read/write loop (protocol version 2). One thread per request (at most 64), so cancels and reads arrive
  during a long copy; at most 256 open handles; paths must be absolute, without
  NUL, at most 64 KiB. Invalid requests are answered `Invalid` and nothing is
  done; an oversized or broken frame ends the helper, as does the end of its
  stdin (running requests are cancelled first). It never runs a program. As
  root, `remove_tree` does not ask about read-only folders.
- *Client* (`helper/client.rs`): `HelperConnection` over any `Read`+`Write`
  pair; a reader thread routes responses by id. When the helper's output ends
  every waiting and later call fails with `VfsError::Helper(HelperError)`
  (`Exited`; `AuthenticationCancelled`/`NotAuthorized` from `pkexec`'s exit
  codes 126/127) instead of hanging. `HelperVfs` implements `Vfs` for absolute
  `Location::Local` paths: the helper's `LocalVfs` info plus `SERVER_SIDE_COPY`
  and `ELEVATED`, without `TRASH` and `WATCH`, so copy jobs between two
  `HelperVfs` locations call `copy_file_with_mode` (one request, the data
  never passes through lcmd; the job's byte progress follows `Copied`) and
  moves use `rename`. The mode the file gets at the end goes with the request
  (`CopyFile::mode`, protocol version 4): the helper makes its temporary file no
  more open than that. `copy_file_new` (`CopyFile::free`, since protocol version
  9) is for a name that is to be free: the finished file gets it without
  replacing anything, and the job asks when it was taken meanwhile. `request_counts` counts the requests sent (tests);
  `set_native_copy` follows `file_ops.native_copy`. `count_attributes` and
  `change_attributes` run the permissions walk in the helper.
- *Owner of what a job makes* (`fileops/ops/owner.rs`, `helper/created.rs`,
  since protocol version 6): the job decides once whom its copies are to belong to
  (setting or question) and sends `Give { path, owner, mode }` when an item is
  finished; a folder when everything is in it. The helper does not trust the
  path: it remembers what it created (device, inode, birth time; at most
  500,000 items), opens the path with `O_PATH | O_NOFOLLOW`, and changes the
  owner of that descriptor only if it is one of them, so neither a file that was
  there before nor one swapped in, by a link or a hard link, can be given away.
  `Given::OfSource` takes the owner the helper read from the source it had
  opened. Changing the owner comes before the mode, and set-ID bits are kept
  only when the source had them for the same user or group, set-group-ID
  moreover only on root's files (the new owner could write to the file before
  the bit is set). A refusal by the
  file system leaves the copy with root and is told once per job. On a server
  that stores root's files for somebody else (NFS with `root_squash`) the helper
  finds out for whom with a file of its own, or it would not know its folders
  and links again.
- *Where the helper works* (`helper/place.rs`): whoever owns a folder can put a
  link in the place of anything in it at any time, so a path that was checked
  says nothing. Every request with a path opens the folder step by step
  (`openat`, `O_PATH | O_NOFOLLOW`) and works through that descriptor
  (`/proc/self/fd/N/name`). A link that a user other than root, the helper's own
  or the one who started it (`PKEXEC_UID`) owns, or could have put into a folder
  of theirs, is followed only to what belongs to that same user, else the request
  fails with `HelperError::ForeignLink`. Listing and reading keep the same rule as
  writing: the helper cannot tell a panel that shows a folder from a job that
  copies it. So a link of another user to a public folder of root's
  (`/home/other/www` to `/var/www`) is not opened as administrator either; the
  message says to go to where it leads. `Stat` and the entries of a listing still
  tell of any link whether it is broken or leads to a folder. `Info` answers for
  such a link with the error, and the client describes the path with the user's
  own rights.
  `ChangeAttributes` (`perms::apply_guarded`) opens each entry it
  changes from the descriptor of its folder, and looks at it and changes it
  through that descriptor;
  links in the tree are not followed. What the rule keeps it from is a failure of
  that item (`Step::ForeignLink`), named as lcmd named it.
  *Hard links* are not something to refuse to follow. With
  `fs.protected_hardlinks` = 1 (set by systemd and most distributions) Linux lets
  a user make one only to a regular file that is their own or that they may read
  and write, without set-ID bits: nothing they could not reach already, though a
  recursive change of the owner in their folder still gives them such a writable
  file. Where it is off, a file with several names is refused
  (`HelperError::ForeignHardLink`) if the folder belongs to another user and the
  file does not belong to them, or if anybody may write to the folder.
- *Launcher* (`helper/launch.rs`): `spawn_helper(program, args)` (the app passes
  `pkexec` and the helper found by `find_helper(current_exe)`:
  `helper_candidates` are next to the executable, `<prefix>/libexec` and
  `INSTALLED_HELPER`, `/usr/libexec/lcmd-helper`, the path the polkit policy
  `data/io.github.mrgryzon.lcmd.policy` names in its `exec.path` annotation;
  the `.deb`, the binary tarball and the Arch package install both).
- *Routing an elevated session* (`VfsRegistry`): `elevate(Arc<HelperVfs>)`
  makes the helper the backend of every `Location::Local` (listing, reading,
  jobs, archives opened from local files); `unelevate()` returns to
  `LocalVfs`, `drop_dead_elevation()` does so when the helper's connection has
  ended (its calls already fail with `VfsError::Helper`), and `local()` gives
  the current local backend for code outside the registry (sync planning,
  multi-rename). `native_path(location)` is the only way to a `std::fs` fast
  path: it returns a path only when the backend's `Vfs::native_paths()` is
  true (plain `LocalVfs`), so the fast paths are unchanged when not elevated
  and never taken when elevated. The jobs ask the backend instead: folders
  and parents through `create_dir`/`stat`, links through `create_symlink` and
  `hard_link`, kept modes through `set_permissions`, streamed copies into a
  temporary sibling renamed over the target, moves through `rename` within the
  helper, or `rename_new`, which never replaces, where the name is to be free (copy + delete across file systems is still `copy_file` in the
  helper), permissions through `count_attributes`/`change_attributes`. Pack
  and Unpack (`fileops/ops/archive/elevated.rs`) stage in a user-owned temporary
  folder: sources and archives are downloaded through the helper, the archive
  code works on the staged copy and the result is uploaded with a copy job
  (so parsers never run with administrator rights). For a 7z the copies lie as
  the sources do below their common folder, which 7-Zip's names start at; for
  other formats each source has a folder of its own. Search walks and reads
  through the `Vfs`, multi-rename through `RenameFs`, sync, disk usage and
  branch view without following links (no inode identities through the
  helper). Archives read by external tools by path (RAR, 7z) and archive
  writes are refused with a reason.
- *Exceptions* (enforced in `policy::check` through `DenialCode::Elevated`
  when the side's `FsInfo` has `ELEVATED`, so the UI can grey them out with the
  reason): no trash (delete permanently instead), Edit, Test archive and
  Update archive. Open with an application and the terminal run as the user
  and are allowed. There is no folder watcher (`WATCH` missing): the app
  refreshes elevated panels itself. The app's `LocalVfs` call sites (folder size
  in the metadata view, search hit messages, refreshing search results,
  `folder_entry`) use `registry().local()`; the usage view's resolver falls
  back to `LocalVfs` only when its registry is gone.
- Tests: unit tests in `helper/tests.rs` and `protocol.rs` (framing, garbage,
  proptest on arbitrary bytes, refused requests, cancel of a long copy, a helper
  that ends, the copy job using `copy_file`); the VFS conformance suite against
  an in-process server (`lcmd-core/tests/helper_conformance.rs`) and against the
  spawned `lcmd-helper` (`lcmd-helper/tests/spawned_helper.rs`, with a killed
  helper); `helper/routing_tests.rs` runs the jobs in an elevated session
  through a proxy that maps a virtual root (missing on the client side) to a
  temporary folder, so any client-side `std::fs` access fails, and compares
  the results and request counts with plain `LocalVfs` runs (copy, overwrite,
  moves, delete, trash refusal, attributes, links, pack/unpack, search,
  progress of a slow copy, a helper killed mid-job, refused actions).

#### Archives and adding an archive format

`ArchiveVfs` (`lcmd-formats/src/archive/`) browses archives (and changes those whose format allows it, below) and
delegates everything format-specific to an ordered list of `ArchiveFormat`
implementations: `RarFormat` (`archive/rar`, through 7-Zip or unrar,
`lcmd-formats/src/rar.rs`; an `unrar` that is `unrar-free`, known by its
version output, is left out, and a listing without members counts only when the
tool reports the archive it read), `SevenZipFormat` (`archive/7z`, through 7-Zip), `ZipFormat`
(`archive/zip`), `TarFormat` per codec
(`archive/tar`, `archive/tar.gz`, `archive/tar.bz2`, `archive/tar.xz`,
`archive/tar.zst`) and `CompressedFormat` for single compressed files
(`archive/gz`, `archive/bz2`, `archive/xz`, `archive/zst`), `UdfFormat`
(`archive/udf`, UDF-only disc images and UDF bridges whose ISO 9660 tree is
only a stub, through 7-Zip; `Probe::disc` from `iso::disc_kind`, rule in
`archive/iso/bridge.rs`), `CueFormat` (`archive/cue`
and `archive/bin`, CD images, below) and `IsoFormat`
(`archive/iso`, ISO 9660 with Joliet and Rock Ridge, read by the bounded parser
in `archive/iso/`) and `FatFormat` (`archive/fat`, FAT12/16/32 floppy and
superfloppy images, read by the bounded reader in `archive/fat/`, detected by
the boot sector in `Probe::head`) and `SquashFsFormat` (`archive/squashfs`,
SquashFS 4.0 images and AppImages, below) and `MessageFormat`
(`archive/message`, e-mail messages, below; asked first, as a compressed message
would count as a single compressed file) and `MailboxFormat` (`archive/mbox`, mailboxes
in one file, below); plain TAR comes last, for content
without a known signature whose first block is a TAR header with a valid
checksum, or that starts with at least two zero blocks and holds nothing but
zeros in `Probe::head` (an empty archive). The first format whose
`detect(&Probe)` accepts the archive (lowercase name, first 64 bytes, the
first 2 KiB, size, and the volume descriptor identifiers from sector 16 on)
indexes it.
`vfs::is_archive_name` (the built-in formats' `suffixes()`), with
`ArchiveVfs::is_plugin_name` for the types of [plugins](#plugins), is the
test the app (Enter, Ctrl+Page Down) and search ("Search in archives") use
to decide whether a file is an archive (Enter leaves e-mail messages to their
application, told by `archive::is_message_name`); `archive::is_archive_file` adds `.img`
files that are disc images by content and floppy image names (`.img`, `.ima`,
`.flp`, `.vfd`, `.dsk`) with a FAT boot sector, and disk image names (`.img`,
`.raw`, `.vhd`, `.vdi`, `.qcow2`, `.qcow`, `.vhdx`, `.vmdk`) with a
container signature (VHD footer, VDI or QCOW header, VHDX identifier, VMDK
header or descriptor) or a partition table
(Enter), `.snap` and `.sfs` files that hold SquashFS, and volumes of multipart archives whose set exists. Ctrl+Page Down
opens any regular file as an archive whatever its name.

**E-mail messages.** `archive/message_format.rs` lists the parts of a message;
`archive/mail/` reads it. `mail/mime.rs` finds the parts in one pass, line by line,
with a stack instead of recursion, and keeps for each only where it lies and how it is
encoded. `mail/body.rs` and `mail/text.rs` decode in pieces of any size (transfer
encoding, then the character set to UTF-8), the first time only to count, so a member
has exactly the size that was listed. Limits: `MAX_DEPTH`, `MAX_PARTS` and `MAX_HEADER`
in `mail/mod.rs`, and those of every archive. Damage never fails a message, only a
compressed file that breaks off does. `mail/stored.rs` opens what Dovecot compressed.

Messages saved by Outlook (`.msg`, `.oft`) have a reader of their own in place of
`mail/mime.rs` and share the rest. `mail/compound.rs` reads the compound file (MS-CFB):
it looks the allocation table up in cached blocks, walks every chain once when the file
is opened, with no more steps for all of them than the file has sectors, and keeps at
most `MAX_ENTRIES` entries of the directory. `mail/outlook.rs` finds the texts and
attachments in the MAPI properties, `mail/rtf.rs` decompresses RTF and takes out the web
page or text in it. An attached message is a storage of the file; `mail/rebuild.rs`
gives it as a compound file made while it is read, whose size follows from the
directory alone, so it opens, is copied and has its limits like any nested archive.
A member of another archive and a file on a server are copied to memory or a temporary
file first, as the streams are read in any order. The look at a file that may be a
message comes before that and has a limit of its own (`PROBE_COST`); a compound file that
needs more counts as a message until it is opened. A stream whose end is missing is listed as long as it
is, and reading it ends with an error.

Which files are messages is decided by name and content (`mail/names.rs`). A name with
`.eml`, or with the size or flags of a Maildir, is an archive name everywhere (search,
servers, archives in archives). A plain Maildir name counts only in `cur` or `new`, on
Right and in the search, where the first bytes are read; no list reads a file for it.
Names with `.msg` and `.oft` belong to other files, too, so they always need a look at the
content (`needs_content_probe`): on Ctrl+Page Down, on Right (for files in archives with
`ArchiveVfs::is_message`), and in the search. Enter never reads a message: the app
gives it to its default application by its name (`is_message_name`).
A Maildir name is never one that another format or a plugin reads (`1700000000.backup.tar.gz`), and a
compressed file with such a name counts only when a header starts in it
(`holds_message`, which decompresses at most the first 1 MiB of the file).

**Mailboxes in one file.** `archive/mailbox_format.rs` lists the messages of an mbox
file as `.eml` members; `mail/mailbox.rs` finds them. `Messages` reads the file once from
start to end in a window of 1 MiB. A line separates two messages only when it is `From `
with a date and a header field follows (Thunderbird's bare `From ` needs its
`X-Mozilla-Status`). A `Content-Length` counts only when a separator or the end of the
file is exactly where it points; until that is known, at most `MAX_PENDING` separators
wait. A `>From ` is never undone, as nothing in the file says whether the `>` was added. A
member keeps only its offset and size, so opening one seeks and reads nothing else, and
the index needs less than 1 KiB for a message. Limits: `MAX_MESSAGES` and those of every
archive. The names (`names::in_mailbox`) hold the time in UTC, so they do not depend on
the time zone here.

No name says for certain that a file is a mailbox, so the format has no suffixes.
`MailboxName` tells which names are worth a look: `.mbox` and `.mbx` (also
`needs_content_probe`), and names without an ending or in a folder of mailboxes. The look
(`archive::is_archive_file`, `ArchiveVfs::is_mailbox`) comes when a file is opened and in
the search, never when a folder is listed.

**Columns of messages.** Sender, subject and date (`custom:mail:sender`, `…subject`,
`…date`) are custom columns built into `CustomColumns` (ids with a `:`, which a
column of the user cannot have), offered in every view with columns and added with a
button; one that is not shown is not even made. Their values are fields (`mail.*`, `tools/plugin_fields/messages.rs`)
of the same store and reader as those of plugins: asked for the rows in view, and
for all files when the folder is sorted by one (`window/field_sort.rs`), and given
up with the row or the folder. The reader opens the file through the window's
`VfsRegistry` (at most four at a time, two on servers; archives are left out, as
opening a member can mean unpacking the archive) and calls
`archive::message_fields` (`mail/summary.rs`), which reads at most 64 KiB of the
header, 1 MiB of a compressed file, and of a message of Outlook the directory and
property streams within a bound on blocks and steps back. All three values are kept
per path, size and time; the flags of a name in a Maildir are not part of the path.
While no column is shown or sorted by, nothing of this runs.

**Multipart and self-extracting archives.** `archive/volumes.rs` recognises
volume names (`.7z.001`, `.partN.rar`, `.rar` + `.rNN`, `.zNN` + `.zip`,
`.<archive ext>.001`), maps a later volume to its main one (the app opens that;
`ArchiveVfs` refuses a later volume naming it; for RAR sets the main volume
may be a program, `name.part1.exe` or `name.exe`, when no `.rar` main volume
exists, and the SFX scan then finds the RAR header in it) and collects a `VolumeSet`
from the folder (consecutive, regular files, at most `MAX_VOLUMES`; a missing
one is named). Every volume's size and time go into the index `Fingerprint`.
7z, RAR and spanned ZIP sets go to 7-Zip or unrar by their main path
(`-t7z.split` for `.7z.001`, `SpannedZipFormat` with `-tzip`); other sets are
read through `JoinedReader`, which checks each part's identity and length as
it opens it, and are detected by the name without the number. `Probe::volumes`
carries the kind to `detect`. `archive/sfx.rs` finds the archive after a PE or
ELF stub (`Probe::sfx`) for local files only: ZIP by its end record in the last
64 KiB and a central directory where it says, 7z and RAR by a forward scan of
the first 4 MiB whose hits count only with a valid header CRC (stubs carry
decoy signatures); 7-Zip gets the matching `-t` switch. An ELF program may
also be a type 2 AppImage: its SquashFS image is looked for where the ELF file
ends (program and section headers), then by a scan of the same bounds
whose hits count only when the whole superblock is plausible; an AppImage
without one gives `Payload::AppImage` with the reason (DwarFS or unknown).
Type 1 AppImages are ISO images. Enter never comes here: programs are run
first. `update_refusal` makes
both kinds read-only. `fileops/ops/archive/detect.rs` (`read_source`) applies the same
mapping for Unpack and Test.

The SquashFS reader (`archive/squashfs/`) is one reader for two uses:
`SquashFsFormat` (`squashfs_format.rs`) opens an image that is a file, or the
one after an AppImage's program, and `SquashFsDriver` (`vdisk/squashfs_fs.rs`)
a partition; both list through `vdisk_format::add_entries`, so names and links
follow the rule for file systems below. It works on any `Read + Seek`,
bounds entries, depth, path length and text, decodes at most one metadata
block (8 KiB) or data block (1 MiB) at a time, keeps small caches of metadata
and fragment blocks, and visits every folder once, so an image whose folders
form a loop is refused. The decoders are those of the other formats
(`flate2`, xz and lzma with a memory limit, zstd, `archive/lzo.rs`) and the own
`squashfs/lz4.rs`. `FsDriver::read_only_message` gives the reason a file
system that is read-only by design cannot be changed.

The FAT reader works on a `fat::Region` (offset and length) of an image, so a
partition of a disk image can be read the same way: `FatVolume::open` checks
the boot sector, `FatVolume::scan` walks the folders (each folder cluster read
once, depth, entry and path budgets) and `FatVolume::file_reader` streams a
file along its cluster chain, refusing loops, free, bad and reserved clusters
and chains that end early. `Member::attributes` carries the FAT attribute bits
to the `win.*` properties and the hidden flag.

`fat::FatWriter` (`archive/fat/write.rs`, used by `FatFormat` to change
images in place, below) writes to
a FAT12/16/32 volume in a `Region` of any `Read + Write + Seek`: it refuses
unsafe volumes when opened (differing FAT copies, dirty flags, looping or
cross-linked chains; it reads the whole FAT and every folder once), creates
folders, writes files from a stream, deletes, renames and moves, sets times
and attributes. Long names get VFAT slots and a Windows-style 8.3 alias with a
numeric tail. Writes are ordered (data, then every FAT copy, then the directory
entry; deleting: entry first, then the chain), so an interruption leaves at
worst lost clusters; the module documentation has the details.

**Writable archive formats** (`archive/writable.rs`). A format opts in to
being changed in place with `ArchiveFormat::writable_at(state, inner)` and
`open_writer(file, inner, &WriterContext)`, which returns an `ArchiveWriter`
(create folder, write a file from a `Read`, remove a file or an empty folder,
rename/move, set the modification time, report a member as indexing would add
it, free space, `sync`); errors are
`WriteFailure`s (`io::Error`s whose kind says what failed, `NeedsCheck` for a
volume that is not safe to change, `Cancelled`). `FatFormat` (the
`FatWriter` on the image file) and `DiskFormat` (FAT and exFAT partitions of
writable disk images, below) implement it. `write_refusal_at` gives the reason a part
of an archive is read-only (`ReadOnlyReason::Image(message id)`: the
partition list, a dynamic container, a QCOW2 image with an external data
file, a file
system without a writer). For a deferred folder (a partition indexed when it
is opened) the volume check runs when the folder is indexed and is kept with
its subtree; changes patch the subtree they touched and keep the others
(`ArchiveWriter::space_at` gives the free space of the volume at a path,
`refreshed_state` the format state after a change, such as a QCOW2 block map
that grew).
`ArchiveVfs` does the rest for every such format: `info` adds `WRITE`,
`CREATE_DIR`, `REMOVE`, `RENAME`, `MOVE` and `ATOMIC_REPLACE` (never `TRASH`:
deletes are permanent) only for an archive that is a local file
(`ReadOnlyReason::Nested` otherwise) on a writable mount (`Mount`) that the
user may write (`Permission`) and whose volume was found safe when it was
indexed (`NeedsCheck`; the index runs `open_writer` on a read-only handle);
the policy and the UI (`policy_ui::changed_in_place`) then treat the archive
like any file system, with that reason when it is read-only; entries of such
an archive are read-only only by their own attribute. Each change takes a
process-wide lock per image file (device and inode, or the path), which also
keeps the writer open between changes while the file's `Fingerprint` (size,
times, generation) is the one lcmd left (so a FAT writer surveys the volume
once, not per file); it runs the change, syncs, bumps the image's generation
(part of the `Fingerprint`, so no stale index survives a change made within
the file-time resolution), patches the cached index with the members the
change touched (`ArchiveWriter::member`; dropped instead when that fails) and
drops the cached indexes of archives inside the image. A copy of many files
into an image therefore costs about the same per file whatever the image
holds. `open_write` spools the data and stores it on `flush`
(`ATOMIC_REPLACE`: copies write in place and a dropped, unflushed writer
changes nothing; data beyond the free space fails while written); `remove`
with `recursive` removes the children first; `rename` within one image renames
in place (the move job uses it for archive-to-archive moves) and is
`Unsupported` across images or out of one, so jobs copy and delete.
`Vfs::set_modified` (default `Unsupported`) sets a member's modification time:
copy jobs call it on targets other than local files when they keep times.
Attributes are not changed. Panels inside such archives are
refreshed after every job (there are no change notifications), and the panel
shows the image's free space (`ArchiveVfs::free_space`).

Virtual hard disks (`DiskFormat`: `archive/vhd`, `archive/vdi`,
`archive/qcow2`, `archive/vhdx`, `archive/vmdk`, `archive/disk` for raw disks
with a partition table) are read in three layers in `archive/vdisk/`, two of
them plug-in points (an optional decrypting layer sits between the last two,
below):

1. **Containers** (`vdisk/container.rs`, registered in `vdisk::CONTAINERS`):
   a `Container` has a kind id (`archive/vhd`), a label, file name suffixes,
   a probe on `ContainerProbe` (the first `HEAD_BYTES`, the last `TAIL_BYTES`
   when `needs_tail()`, the size) and `open(&mut ContainerInput) -> Disk`
   (the image as `&mut dyn ReadSeek`, its length, and `Siblings`, the folder
   of a local image for formats with extent files). A `Disk` is a logical
   size and a `BlockMap` (`vdisk/device.rs`): asked for a logical offset, the
   map returns an `Extent` (a length and a `Backing`: `Zero`, `Image { file,
   offset }` or `Compressed { chunk, within }`, a `Chunk` being a range of an
   image file that decodes with `Codec::Deflate`/`Zlib`/`Zstd` to exactly
   `decoded` bytes, at most `MAX_CHUNK_BYTES`). Maps that load tables on
   demand read them through `FileAccess` and keep them behind a lock; image
   files other than the image itself (numbered from 1) are opened through the
   disk's `ImageFiles` (`SiblingFiles` for plain file names next to a local
   image). `DiskReader` is `Read + Seek` over the logical bytes (`Send`, cheap
   to create per member read; a few decoded chunks cached per reader). Raw
   disks (`LinearMap`), VHD and VDI (`TableMap` over the checked block table,
   `read_block_table`), QCOW2 (`vdisk/qcow2.rs`: its own map, the checked
   L1 table read when opened, L2 tables read on demand into a bounded cache
   and each entry checked when used; compressed clusters as `Chunk`s), VHDX
   (`TableMap` over the payload entries of its BAT) and VMDK
   (`vdisk/vmdk.rs`: a map of extents, flat ones in sibling files, sparse ones
   with grain tables loaded on demand into a bounded cache, compressed grains
   as `Codec::Zlib` chunks) are the built-ins. **Internal snapshots**
   (`vdisk/snapshot.rs`): a container whose image keeps earlier states of
   the disk (QCOW2) gives its `Disk` an `InternalSnapshots`
   (`Disk::with_snapshots`). `Disk::snapshots` lists them (read from the
   image when asked, not when it is opened) and `Disk::snapshot` opens one
   as a read-only `Disk` (`SNAPSHOT_WRITE_MESSAGE`) of the snapshot's size
   with its own map, sharing the rest (parent chain, image files,
   decryption), so a snapshot of an overlay reads through the backing chain
   like the current state. `DiskFormat` lists them in a `Snapshots` folder
   at the root (translated; a free name when the root file system has that
   entry), one deferred folder per snapshot (`snapshot::folder_names`: safe
   and unique names); entering one opens the snapshot's disk and scans the
   file systems of all its partitions at once (a deferred folder cannot hold
   deferred folders), keeping the snapshot's disk with each scan
   (`Scanned::snapshot`) for reading members. Paths in `Snapshots` belong to
   no volume of the current disk, so writes there are refused; a snapshot
   table that cannot be read is a deferred `Snapshots` folder that fails to
   list with the diagnosis. **Adding a container:** a new file in
   `vdisk/` with a unit struct implementing `Container` (and its `BlockMap`),
   a `mod` line, one entry in `CONTAINERS` (probing order; raw disks last,
   `after_volume_images()`); `builtin_formats`, `is_archive_file`
   (`has_disk_suffix`), the nested-archive tail read (`wants_tail`) and Unpack
   (`fileops/ops/archive/disc.rs`) pick it up.
   **Writable block devices** (`vdisk/device.rs`): a container that can be
   written gives its `Disk` a `WriteSupport::Writable(open)`, which opens a
   `WritableMap` on the image file: `allocate(offset, image)` returns an
   `Image` extent that may be written in place (allocating what is needed),
   `commit(image)` makes pending metadata durable, `snapshot()` is the map
   the index reads after a change. `DiskWriter` is `Read + Write + Seek` over
   the logical bytes of the disk (bounded to its size; fail-stop: after an
   error every further call fails; `flush` commits), and `PartitionDevice`
   restricts it to one partition: a write that would cross the partition's
   end is refused before anything is written. Raw disks and fixed VHDs
   (`LinearMap`, the VHD footer after the disk is never touched) write in
   place. Split raw images (`vdisk/split.rs`: `name.001`, `name.002`, …
   found by name next to the first part, checked for gaps, sizes, count and
   file type; refusals in `Category::SplitImage`) use `SplitMap`: logical
   byte `n` is byte `n % part_bytes` of image file `n / part_bytes`; the
   later parts are opened through `SplitParts` (`ImageFiles`: no symbolic
   links, `O_NONBLOCK | O_NOFOLLOW`, identity and size checked on every
   open) and written through `ImageFiles::open_writable` (bounded to the
   part's size; `check_writable` before the first change). `DiskWriter`
   writes `Image` extents of any file, splitting at extent ends, so a write
   across parts lands in both; readers and writers keep at most
   `MAX_OPEN_FILES` image files open (writers sync one before closing it). QCOW2 (`vdisk/qcow2_write.rs`) writes allocated, uncompressed
   clusters whose refcount is 1 (COPIED) in place; zero or unallocated
   clusters get a new cluster at the end of the image (with a new L2 table
   and refcount blocks when needed: refcount blocks describe themselves,
   `refcount_order` 0–6), compressed clusters are copied into a new cluster
   and their refcount decremented. Internal snapshots: clusters without
   COPIED (refcount above one, counted per L1 table that reaches them, as
   QEMU counts) are copied on write and the old one's refcount decremented;
   an L2 table shared with a snapshot (L1 entry without COPIED) is copied
   first, as QEMU's `l2_allocate` does (the copy's entries keep their
   clusters, whose refcounts do not change; the old table's drops by one);
   snapshot tables are never written and the active L1 table is never shared.
   Extended L2 entries (16 bytes with a subcluster bitmap): a cluster of the
   disk's own gets zeros written into its unallocated subclusters and every
   subcluster marked allocated before writes land in place; new clusters are
   fully allocated. A refcount block past the end of the refcount table
   moves the table (QEMU's `alloc_refcount_block`/`qcow2_refcount_area`): a
   table half as large again at least, sized to cover itself, its refcount
   blocks and the rest of the allocation, goes at the end of the image; the
   commit writes it whole, then the header's offset and size in one 12-byte
   write, and frees the old table; the next allocation commits first, so
   there is one move per commit (up to QEMU's 8 MiB limit, past it
   `StorageFull`). Metadata changes are kept in memory and committed in a
   fixed order, each step synced: data, refcount blocks, refcount table
   entries (or the moved table and the header), L2 tables, L1 entries, then
   the refcount decrements of replaced compressed and shared clusters,
   copied L2 tables and an old refcount table; a commit precedes any in-place
   write into a pre-existing cluster and happens on every `flush` (the FAT
   writer flushes after each operation). An interruption therefore leaves
   only leaked clusters (refcounts too high), never a reference to an
   unallocated cluster. Images with a corrupt flag do not open; images with
   a missing or damaged refcount table are read-only with the reason
   (locked images are read-only, `crypt::IMAGE_WRITE_MESSAGE`; legacy AES
   ones always, `qcow2::AES_WRITE_MESSAGE`; LUKS ones are written once
   unlocked, see "Writing into encrypted images" below); lazy
   refcounts are honoured by writing exact refcounts (the dirty flag is never
   set); autoclear bits are cleared before the first change, as QEMU does.
   Images with the dirty flag (lazy refcounts, not closed cleanly: stale
   refcounts) get new ones (`vdisk/qcow2_rebuild.rs`): when the writer opens,
   every cluster's users are counted as `qemu-img check` counts them (header,
   active and snapshot L1 tables with all their `l1_size` entries, snapshot
   table, LUKS header, each L2 table once per L1 entry that reaches it and
   its clusters as often; not the old refcount structures, bitmaps, whose
   autoclear bit goes first, or backing and data files), in 32-bit counts
   per cluster of the file (at most `MAX_REBUILD_CLUSTERS`, 4 Mi: larger
   dirty images are read-only) and two bitsets marking tables. A table
   cluster used twice (cycles, overlaps), a reference past the end of the
   file, a count beyond `refcount_order`, an L2 table or data cluster used
   twice by the current disk, or a COPIED flag that disagrees with the
   counts (as `qemu-img check` checks them) refuses the writer, so a written
   image always passes `qemu-img check`. Before the first change the new refcount
   blocks and table are written after the end of the file (covering
   themselves and some slack), synced, then the header's refcount table
   fields (one write), synced, then the incompatible features without the
   dirty bit, synced: an interruption before the header write leaves the
   dirty image as it was plus unused clusters. An
   external data file (`ImageFiles` file 1, opened by `qcow2::open_data_file`
   with the checks of `parent::inspect`) holds the data clusters at their
   guest offset: the map returns `Image { file: 1 }` extents. Such images are
   read-only (`qcow2::DATA_FILE_WRITE_MESSAGE`): nothing in the image
   confirms that the file it names belongs to it. Dynamic VHD and VDI images (normal, fixed,
   snapshots and undo images; encrypted VDI images once unlocked), VHDX and sparse VMDK images use
   `vdisk/append.rs`, the shared
   pattern for containers that map their disk through a table of equal
   blocks and grow by appending them: `AppendMap<F>` is the `WritableMap`
   over an `AppendFormat` (`block_bytes`, `lookup` of a block's data,
   `prepare` before the first in-place write into a block the image had,
   `append` of a new block at the end with its zeros and anything that must
   follow it, `commit` of the table entries, `snapshot`); `EntryTable` is a
   block table of 32-bit entries with its changed entries. `AppendMap` keeps
   the blocks appended since the last commit, commits before an in-place
   write into an older block, after 1024 new blocks and on every `flush`,
   syncs the new blocks' data before `AppendFormat::commit` writes the
   entries, and stops after an error, so an interruption leaves at worst
   unreferenced bytes at the end of the image, never an entry pointing at
   unwritten data. Dynamic VHD (`VhdWriter` in `vhd.rs`): a new block goes
   where the footer was, the footer is written again after it first (so the
   file always ends with one, else the copy at the start is used), its
   bitmap all set and its data zeros; the BAT entry follows after a sync; the
   footer and dynamic header never change. Before the first write into a
   block the image had, sectors its bitmap marks as absent are zeroed and the
   whole bitmap set (as qemu does; lcmd reads blocks without the bitmap).
   VDI (`VdiWriter` in `vdi.rs`): a new block gets the next block number
   after every one in use (the count of allocated blocks in a consistent
   image) at `data offset + number * block size`; on commit the header's
   `cBlocksAllocated` is raised first, then the block map entries written, so
   an interruption leaves a count ahead of the map (a leaked number), never
   one a later writer would reuse; in a snapshot or undo image a new block
   that was free first gets the parent's bytes (a zero block stays zeros).
   `AppendFormat::begin` runs once per
   writer before its first change. VHDX (`VhdxWriter` in `vhdx.rs`, dynamic,
   fixed and differencing): `begin` writes the non-current header with new
   `FileWriteGuid`/`DataWriteGuid` and the next sequence number, then the
   other one (each CRC-32C checksummed and synced); a block that is not
   present gets a zeroed block at the end of the file, aligned to 1 MiB, and
   on commit its 64-bit BAT entry (`FULLY_PRESENT`, offset in MiB; payload
   entry `i` at BAT position `i + i / chunk_ratio`). BAT entries are written
   in place, not through the log (qemu logs them; an 8-byte entry written
   after its block is durable is atomic anyway, and the log stays empty, so
   every reader sees a cleanly closed image); an image with a non-empty log
   has it replayed into the file first (`ReplayFirst`). Monolithic sparse VMDK (`VmdkWriter` in `vmdk_write.rs`):
   `begin` replaces the eight hex digits of the embedded descriptor's `CID`
   in place (qemu and VMware change it on the first write, so delta disks
   notice); grain tables are loaded through `lookup`'s `FileAccess` (a few
   clean ones cached, changed ones kept until committed); a new grain goes to
   the end of the file aligned to the grain size, a missing grain table (and
   its redundant copy) is appended zeroed; on commit the grain table entries
   are written to the primary then the redundant table and synced, then the
   directory entries of new tables (primary, then redundant) and synced.
   VMDK descriptors with extent files (`ExtentsMap` in
   `vmdk_extent_write.rs`; monolithicFlat, twoGbMaxExtentFlat/Sparse, vmfs,
   also delta images) re-read the descriptor and extents when the writer
   opens, change the descriptor's `CID` in place first (synced), write flat
   extents in place and each sparse extent through its own
   `AppendMap<VmdkWriter>` (created when first written; the parent's bytes
   read at the extent's logical offset), committing the other extents'
   grains before a write lands elsewhere. It writes files other than the
   image through `WritableMap::allocate_in`/`commit_in` and the
   `WriteFiles` of the `DiskWriter` (one handle per file, opened by
   `ExtentFiles::open_writable` like split parts: plain name, no link,
   same identity, a flat file of the same size and bounded to it). Only
   `RW` flat and uncompressed sparse extents in distinct regular files
   (not the descriptor, flat ranges not overlapping, a sparse file used
   once) are writable; otherwise `EXTENT_ACCESS_WRITE_MESSAGE`,
   `EXTENT_LINK_WRITE_MESSAGE`, `STREAM_EXTENT_WRITE_MESSAGE` or
   `ESX_WRITE_MESSAGE`. Compressed (streamOptimized) images
   (`StreamWriter` in `vmdk_stream_write.rs`) cannot change a grain in
   place: a written grain is decoded into a staging buffer of the writer
   (`WritableMap::files`: image file 1 of the writer only; at most 32 MiB
   and 1024 grains, then committed), and on commit every staged grain is
   zlib-compressed and appended after a grain marker. With the grain
   directory in the header (qemu's layout) the new grains are synced, then
   the grain table entries are written in place (primary, redundant), then
   directory entries of new tables. With `GD_AT_END` (VMware's layout:
   tables, directory, footer and end-of-stream marker at the end) the header
   is first pointed to the current directory (readers stop depending on the
   end of the file), then grains, new copies of the changed tables, a new
   directory, footer and end-of-stream marker replace the old tail, then
   the header gets `GD_AT_END` back; each step synced. Replaced grains
   become garbage. Every other `Disk::new` without `Disk::writable` is
   read-only with `WRITE_UNSUPPORTED_MESSAGE`.
   **Parent chains** (`vdisk/parent.rs`; scope, decisions
   and references: [DISK_IMAGES.md](DISK_IMAGES.md)): a container whose image is a differencing
   or snapshot image returns its disk with a `ParentLink`
   (`Disk::with_parent_link`: the stored paths, the identities the parent
   must report through `Disk::identities`, a format hint) and maps the
   ranges it does not hold to `Backing::Parent`. `parent::resolve` finds the
   chain of a local image (none for images inside archives): candidates are
   the stored relative paths against the child's folder, stored absolute
   paths (Windows drive paths only on Windows, elsewhere by their name;
   network `\\server` paths never), then the bare name in the child's
   folder and the folder above, and, when none of them is the parent and
   the disk has a `ParentScan` (`Disk::with_parent_scan`: formats that name
   their parent by identity only, VDI), the files of those two folders with
   the scan's suffix whose header holds the identity (bounded by
   `MAX_FOLDER_SCAN` names and `parent::MAX_SCANNED_HEADERS` headers); a
   candidate must be a regular file after
   `stat` (a device, FIFO or socket is never opened; on Linux the open uses
   `O_NONBLOCK` and the open file is checked again), probe as a container
   (the hint first) and have the link's identities; a link without
   identities (a raw hint, QCOW2 backing files: `qcow2.rs` gives the stored
   name and the backing format extension as the hint; an explicit raw hint
   is never probed, so a guest's bytes cannot pose as an image with a parent
   of its own) accepts only files with a
   disk image suffix of a registered container (`parent::NAME_RULE`), so a
   hostile image cannot name `~/.ssh/id_ed25519` as its raw parent and have
   its bytes shown or copied into the image on a write. At most
   `parent::MAX_CHAIN` (64) images; a file reached twice (device and inode,
   volume serial number and file index on Windows: `lcmd_core::file_id`) is
   a loop. Refusals carry
   `Category::ParentImage(ParentProblem)` (missing, changed, loop, too long,
   unreadable, has children) with the stored references and every path tried
   as items. `DiskFormat`, Metadata (`summary.rs`) and Unpack/Test
   (`fileops/ops/archive/fat_image.rs`) resolve the chain, unlock locked parents
   with the same password flow as the image (`parent::ChainKeys`: a parent
   whose lock has the same `header_digest` as an image above it, such as
   the snapshot of an encrypted VDI, which uses its base's key store, reuses
   that key without asking), and join it with
   `parent::assemble` (`Disk::with_parent`: the parent's `Disk` and its
   image file, kept open as a `PinnedFile` read at positions);
   `DiskImage::from_disk` refuses a link that was not resolved. `DiskReader`
   reads `Parent` extents through the parent's own reader, recursively
   (zeros past the parent's end). Only the top image is written: a
   `WritableMap::allocate` gets the chain's bytes (`ParentBytes`), so a new
   block (`AppendFormat::absent_at` is `Parent`: per block, so a VMDK
   child's zero grains stay zeros) or QCOW2 cluster or subcluster that read
   through the parent holds them before the write lands; and before the first write `parent::child_of` looks in the
   image's folder and its direct subfolders (at most `MAX_FOLDER_SCAN`
   names) for an image whose link resolves to it, which refuses the write.
   The chain is listed in the image facts of diagnoses and in Metadata
   ("Image chain"); a parent whose file was modified at another time than
   its child says (`Disk::with_parent_modified`, VHD), or whose
   `Disk::version` differs from the child's `Disk::parent_version` (VDI:
   `uuidModify` against `uuidParentModify`), gets a note in the image facts
   (`Resolved::notes`), no refusal. VMDK delta images
   (`vmdk.rs`: `parentCID` as the identity, every VMDK's own `CID` as its
   identity, `parentFileNameHint` as the stored path; `ESXi` snapshot
   extents, vmfsSparse `COWD` and seSparse, are read by `vmdk_esx.rs` from
   the layout qemu's `block/vmdk.c` reads, read-only) and differencing VHDs
   (`vhd.rs`: the footer's Unique ID as the identity; a block's sector
   bitmap maps sectors to the image or the parent, `DiffMap`),
   differencing VHDX images (`vhdx.rs`: the parent locator's
   `parent_linkage` as the identity, every VHDX's `DataWriteGuid` as its
   own; `NOT_PRESENT` blocks read from the parent, `PARTIALLY_PRESENT` ones
   by the chunk's sector bitmap block, zero states as zeros) and VDI
   snapshots and undo images (`vdi.rs`: `uuidLinkage` as the identity, every
   VDI's `uuidCreate` as its own; the parent's `location` from the media
   registry of the machine's `.vbox` file as the stored path,
   `vdi_crypt::locations`; a `ParentScan` for `.vdi` files with that
   `uuidCreate`; free blocks read from the parent, zero blocks as zeros) use
   it;
   `AppendFormat::stored` and `AppendFormat::prepare` let the VHD writer
   read a partly held block before its first write and copy the parent's
   bytes into its missing sectors (synced before the bitmap is set; a VHDX
   block then becomes `FULLY_PRESENT`, so the VHDX writer never needs a
   sector bitmap block). The
   synthetic container of `vdisk/parent_tests.rs` tests the layer itself.
2. **Partition tables** (`vdisk/partition.rs`): MBR with extended
   partitions, GPT with CRC checks and the backup header; a disk without one
   is a single volume.
3. **File systems** (`vdisk/filesystem.rs`, registered in
   `vdisk::FILE_SYSTEMS`): an `FsDriver` has an id, `identify(&mut
   VolumeProbe) -> Option<name>` (cheap: the first `IDENTIFY_BYTES` of the
   volume, plus `read_at` for signatures further in), `open(volume, len) ->
   Arc<dyn VolumeFs>` (checks the superblock), `traits()` and
   `properties()` (the property keys its entries carry). A `VolumeFs` scans
   (`scan(volume, ScanLimits, cancel, visit)` reporting `VolumeEntry`s: path,
   file/dir/symlink/special, size, times, Windows attributes, Unix mode,
   uid/gid and a `FileRef` of two `u64`s, kept in `Member::offset`/`Member::aux`)
   and opens one file (`open_file(volume, FileRef, size)`, streamed).
   **Metadata model.** Besides the
   modification time, `VolumeEntry` and the index's `Member` carry `created`,
   `accessed` and `changed` (inode or MFT record change) times, reported as
   the `created`, `accessed` and `unix.ctime` properties (the entry's
   `created` field and extras; the properties dialog shows a "Changed" row
   only when the value exists), and a `special` kind
   (`SpecialFile`: character or block device with its `DeviceNumber` when the
   driver knows it, FIFO, socket; `archive.special`, `EntryKind::Special`).
   Special files are listed, never read (`open_read` refuses them), copied or
   created. Extended attributes and named streams are not part of a scan:
   `VolumeFs::extended(volume, FileRef) -> Extended` (default empty) reads
   them for one file, bounded by `MAX_XATTR_BYTES` (64 KiB of names and
   values) and `MAX_STREAMS` (256) through `Extended::add_xattr`/`add_stream`,
   and `VolumeFs::open_stream(volume, FileRef, name)` (default `NotFound`)
   streams one; only the properties and Unpack call them. Which driver fills
   what: FAT (creation with hundredths, access date), exFAT (creation,
   access), ext (all three with nanoseconds, device numbers in the old and
   new `i_block` encodings, xattrs with POSIX ACLs converted to the
   `getxattr` form), Btrfs (all three; `otime` 0 means not recorded; device numbers
   decoded from the kernel's `dev_t`, major above 20 bits of minor; xattrs from
   `XATTR_ITEM`s in `btrfs/xattr.rs`, checked as the kernel's tree checker
   does, name hash included, ACLs already in the `getxattr` form, the log
   tree's items laid over them), NTFS (all
   three, from `$STANDARD_INFORMATION`), XFS (all three, creation only in
   version 5; device numbers with 18 bits of minor; xattrs from the
   attribute fork, ACLs converted from XFS's own form).
   Attributes or streams a driver leaves out (past the bounds, a second one
   of one name) are named through `Extended::omit_xattr`/`omit_stream`, so a
   file never fails for them: the properties say how many are left out, and
   Unpack and Test report them as skipped `file:name` members (only the
   `user.*` attributes Unpack would set). Unpack (`fat_image::extract_fat`)
   restores modification and access times through `std::fs::FileTimes` (and
   creation times on Windows with `FileTimesExt`), sets only `user.*`
   extended attributes on Linux (`rustix::fs::fsetxattr` on the temporary
   file before it is renamed and its mode applied; best effort, never
   `security.*`, `system.*` or `trusted.*`), writes named streams as
   `file:name:$DATA` on Windows (names checked by the Win32 rules; reported as
   skipped elsewhere or when the target refuses them), and reports special
   files as skipped; Test reports them too. Drivers see only
   their volume (`VolumeReader`: offset 0 is the start of the partition). FAT
   (`vdisk/fat_fs.rs`, an adapter over `archive/fat/`) and ext2/3/4
   (`vdisk/ext/`, our own reader; see below), NTFS (`vdisk/ntfs_fs.rs`,
   over our own reader in `vdisk/ntfs/`), exFAT
   (`vdisk/exfat_fs.rs` over `archive/exfat/`: boot region with checksum and
   backup, FAT or `NoFatChain` data, TexFAT's active FAT, checksummed entry
   sets; writing: see below) and Btrfs (`vdisk/btrfs/`, our own reader, no crate:
   superblock and mirrors, chunk map of SINGLE, DUP, RAID0, RAID1, RAID10,
   RAID1C3, RAID1C4, RAID5 and RAID6 block groups (`btrfs/chunks.rs`: a
   range maps to the places of its first piece on every copy, for RAID5/6
   its data unit and the places of its row, parity rotating one stripe per
   row as the kernel's `btrfs_map_block` lays it; readers take the next copy
   when a device is missing or a checksum fails, then rebuild a RAID5/6
   piece from P, or from Q without P, through `btrfs/raid56.rs`, at most
   one row of 64 KiB blocks at a time; the GF(2^8) math is
   `vdisk/parity.rs`, shared with the LVM raid segments), devices on several partitions
   and image files (`btrfs/devices.rs`: `assemble` groups the volumes of one
   disk by `fsid` when it is opened and gives the lowest device id's volume
   a `Volume::devices` list, whose `fs_layers` then hand the file system the
   whole disk instead of its region; `find_devices` adds devices from
   sibling image files of a local image, opened like split raw parts and
   parents: regular files only, `O_NOFOLLOW|O_NONBLOCK`, identity checked
   again after opening, bounded scan; `DeviceReader` reads a device id
   through either), checked
   B-tree walks with strictly increasing keys, the top-level subvolume at the
   root with linked subvolumes entered like folders, `FileRef` = inode and
   subvolume tree, file data extent by extent with zlib/zstd/a local bounded
   LZO1X decoder; CRC-32C, xxHash64, SHA-256 and BLAKE2b-256 checksums of
   metadata and, through the checksum tree, of every data sector read, a
   mismatch failing the read with the file's name; the log tree of a volume
   that was not unmounted after an fsync is replayed in memory by
   `btrfs/log.rs`, laying its inode items, names, folder ranges and extents
   over the committed trees, or ignored as a whole when damaged, with a note
   from `FsDriver::notes` in the Quick View) are the drivers; file systems without a driver are
   `Recognised` by signature (HFS+, swap, F2FS, ZFS, ReiserFS, JFS, UFS,
   ISO 9660, APFS, LVM2, …; LUKS and BitLocker are `Recognised` only where the
   encrypting layer below does not take them, such as a LUKS of an unknown
   version) and refuse browsing with the reason. A driver may also claim bare volume images
   (`FsDriver::bare_volume(head, len)`, a strict check of the first bytes):
   raw disk images then accept a file without a partition table holding that
   file system, and `DiskImage::open` skips the partition table for it (ext,
   exFAT, Btrfs, NTFS, XFS and SquashFS claim them, ext only when its superblock passes the
   checks of opening it, features aside; FAT volume images are `FatFormat`'s). A driver
   refuses a volume with `DiskError::Invalid` (damaged: shown as "the file
   system of this partition is damaged: …") or `DiskError::Unsupported`
   (shown as it is, e.g. the ext features the reader lacks), or with a
   structured `DiskError::Refused(Refusal)` (category, the reader's text, the
   blocking `Item`s with raw values such as ext `dirdata` 0x1000, and
   `Fact`s): ext, Btrfs, XFS and QCOW2 do. **Diagnosis**
   (`vdisk/diagnosis.rs`): `diagnose(disk, volume, error)` and
   `diagnose_image(image_facts, error)` turn any refusal into a
   `VolumeDiagnosis` (partition, detected file system, signatures matched
   with offsets or, for an unknown volume, the signatures probed and the first
   bytes, `FsDriver::facts` fields, `Category`: unrecognised / not supported /
   features / damaged / encrypted / read error / no files, items, the reader's
   message; `title()`, `report()` as plain English text, `retry_helps()`).
   `FsDriver::check` is the cheap open used by previews. The archive keeps it
   in `PartitionMember::diagnosis` and in the error of a failed listing
   (`VfsError::diagnosis()`); the panel page and the quick view show it. To
   make a driver report better: return a `Refusal` with items and implement
   `facts` (read from `VolumeProbe::head()` plus a few bytes); recognising a
   new file system by signature is one line in `SIGNATURES` and a `Recognised`
   variant. A driver that can write: see **Writing into partitions** below.
   ext2/3/4 is read by our own read-only reader (`vdisk/ext/`, no crate):
   `superblock.rs` (`check_superblock` bounds the geometry by the volume, at
   most 2^20 block groups, and names unreadable features: compression,
   journal devices, `dirdata`; the superblock checksum with
   `metadata_csum`), `inode.rs` (group descriptors with classic, flex and
   `meta_bg` placement and their crc32c or CRC16 checksums, inodes with
   `extra_isize` and their checksums, times with epoch bits), `map.rs`
   (extent trees at most 5 deep with checked headers, ordered keys and tail
   checksums; block maps whose zero pointers are holes over whole subtrees;
   inline data), `dir.rs` (linear and htree folders read leaf by leaf, the
   index blocks skipped and their checksums checked, inline folders), `xattr.rs`
   (in-inode, block and `ea_inode` values, bounded by `MAX_XATTR_BYTES`;
   ACLs converted to the `getxattr` form, `acl_text`/`xattr_text` for the
   properties) and `journal.rs` (jbd2: the journal of a volume that needs
   recovery is scanned in order of sequence numbers, committed
   transactions only, with descriptor, commit and revoke blocks and their
   v2/v3 checksums; the blocks are laid over the volume as an overlay of at
   most 64 MiB, a larger journal refuses the volume, a damaged one is
   ignored with a note; an external journal opens the volume without replay).
   Reads go through `blocks.rs`, a bounded FIFO block cache over the volume
   with the overlay applied; `FileRef::offset` is the inode number.
   XFS is read by our own read-only reader too (`vdisk/xfs/`, no crate):
   `superblock.rs` (geometry bounded by the volume, features refused by name,
   block and inode numbers checked against their allocation group; the
   backup superblocks are not used), `inode.rs` (versions 1 to 3, both
   forms of times and of extent counters), `map.rs` (extent lists and B+trees
   whose level falls at each step, holes and unwritten extents as zeros),
   `dir.rs` (short folders and folder blocks; the hash index behind them is
   not read), `file.rs`, `xattr.rs` (short, leaf, node and remote values)
   and `log.rs`. Metadata of version 5 names its block, owner and file
   system and has a checksum: all are verified. A scan walks from the root
   and enters each folder once; blocks go through `blocks.rs`, a bounded FIFO
   cache; `FileRef::offset` is the inode number. The log is not replayed:
   `log.rs` only finds its last record and sees whether it is the one of an
   unmount. If it is not, `FsDriver::notes` says so, and the scan leaves out
   entries whose inode is unused or damaged, damaged folder blocks and second
   links to a folder, which refuse a cleanly unmounted volume.
   `ArchiveVfs::extended` (through `ArchiveFormat::member_extended`) reads the
   extended attributes of one member for the properties dialog's "Extended
   attributes" group, on a worker thread.
   NTFS is read by our own read-only reader (`vdisk/ntfs/`, no crate), which
   parses only what the driver needs: the boot sector (`check_boot_sector`:
   sector, cluster and record sizes, the volume and the MFT inside the
   volume), file records (`FileRecord::parse`: update sequence fixups, the
   header sizes, attribute headers long enough for the fields read, data runs
   inside the volume, file names and standard information resident; names and
   resident values are checked when read), data runs, attribute lists and
   attribute values (`Volume::value`, through a cache of 64 KiB windows). Every
   size is bounded before anything is allocated (records 32 KiB, attribute
   lists 256 KiB, other metadata reads 1 MiB, 4096 attributes, 256 extension
   records, 2^20 runs) and arithmetic on read values is checked; folder
   indexes (`$I30`) and `$UpCase` are not read. The master file table is
   mapped from its own runs (`MftMap`: the runs of record 0 and of the
   extension records its attribute list names, read as soon as the runs found
   so far map them, at most 256). The scan reads the master file table
   in order (64 KiB windows) and builds the tree from the parent references of
   the file names (`FileRef::offset` is the record number); file data is read
   through the data runs the driver collects (holes, and what lies past the
   initialized size it reads from the attribute header, as zeros). Named
   `$DATA` attributes are the named streams of `VolumeFs::extended` and
   `open_stream` (their names read from the attributes, not the attribute
   list; past `MAX_STREAMS` and after the first of a name they are named
   through `Extended::omit_stream`, which Unpack and Test report as
   skipped). `ntfs/reparse.rs` decodes reparse
   points (bounded by the buffer's own lengths): links (symbolic links,
   junctions, WSL and NFS links; relative targets with `/`, absolute ones in
   Windows form, which `symlink_target_safe` refuses everywhere), special
   files, and the others as `VolumeEntry::reparse`, a translated note shown
   as `archive.reparse_point`. Files compressed by NTFS (LZNT1,
   `ntfs/compressed.rs`) read one compression unit at a time; files compressed
   by Windows' WOF (a WOF reparse point with the provider `FILE`) read their
   `WofCompressedData` stream through `ntfs/wof.rs` (the chunk offset table,
   two entries read per chunk, then one chunk decompressed by `ntfs/xpress.rs`
   or `ntfs/lzx.rs`, canonical Huffman codes in `ntfs/huffman.rs`; output
   bounded by the chunk size), and that stream is left out of their named
   streams. Deduplicated files (reparse tag `IO_REPARSE_TAG_DEDUP`) read
   through `ntfs/dedup/` (no public specification: the layout is the one
   a volume deduplicated by Windows Server 2025 holds, worked out from it
   and documented in `dedup/mod.rs`): the driver finds the chunk stores
   (`System Volume Information\Dedup\ChunkStore\{GUID}.ddp`, their `Data`
   and `Stream` containers) once, in the first scan or in one pass over the
   master file table, and reads the containers through their own data
   runs (a few kept open; a reference to a container generation that is
   gone reads the newest one); the stream map is read an entry at a time
   by a binary search, its last entry checked when the file opens, a chunk
   that moved is found through the container's redirection table, and
   every chunk (stored, or plain LZ77 in `ntfs/lz77.rs`) is checked against
   the truncated SHA-512 its header and the stream map give. The reparse
   point (`FeRp`, `DdRp` records of typed fields) is checked by its
   CRC-32s.
   Files encrypted with EFS (`$DATA` flagged encrypted) read through
   `ntfs/efs.rs` (the `$EFS` logged utility stream: the data decryption and
   recovery fields, each with a certificate thumbprint and the file key
   encrypted with RSA) and `crypt/efs/` (PKCS #12 certificate files, the
   RSA unwrap, the AES-256, 3DES and DESX ciphers of the 512-byte blocks,
   following ntfs-3g's `ntfsdecrypt`). The certificates the user gives live
   in `ArchiveVfs::certificates` (in memory, cleared by
   `forget_passwords`); file systems get them through
   `VolumeFs::with_certificates` when a scan opens them (`vdisk_format.rs`,
   and `fat_image.rs` for Unpack and Test), so a certificate added later
   reads files of images listed before. Without a fitting certificate a read
   fails with `CertificateNeeded` (inside the I/O error; `VfsError::certificate`),
   which names the users: the viewer asks with `archives/efs_certificate.rs`, jobs
   ask through `JobQuestion::Certificate` (`JobCtx::with_efs_certificate`:
   load and retry, skip every such file of the job, or cancel).
   Files a driver cannot read (WOF files of an
   unknown algorithm, deduplicated files whose reparse point has an unknown
   layout, EFS files whose certificate the user did not give) fail `open_file` with `io::ErrorKind::Unsupported` and
   the reason; Unpack and Test skip and report them. Damaged data fails with
   `InvalidData`, which ends Unpack and Test with an error naming the member
   (`fat_image.rs` names the file in read errors).
   A volume whose log (`$LogFile`) says it was not unmounted cleanly is
   replayed when it opens (`ntfs/logfile.rs`, following what ntfs-3g's
   `ntfsrecover` does; there is no public specification): the newer valid
   restart page, then the log pages from the oldest LSN of the NTFS client
   (versions 1.1 and 2.0, the last pages from the tail copies), walked twice
   (first the transactions that ended with `ForgetTransaction` and the open
   attribute table, then their records applied in order). `ntfs/redo.rs`
   applies the redo operations to file records (skipped when the record's
   LSN shows the change is on the disk already; the record protected again
   and checked by `FileRecord::parse`), bitmaps and non-resident values;
   index blocks are not replayed, as the reader never reads them. Changes go
   into an `Overlay` of whole sectors (at most 64 MiB) that every later read
   goes through (`Patched`); nothing is written. Every length, offset, count
   and cluster number of the log is checked, the walk is bounded by one lap
   of the log and 2^20 records, and an unknown operation or pairing of
   operations, a damaged record or restart area, or an error while applying
   one ignores the whole log (`LogState::Ignored`, a note that the latest
   changes may be missing), as does a log that cannot be read (an image cut
   short before it).
   **Adding a file system:** a new file in `vdisk/` with a unit struct
   implementing `FsDriver` and its `VolumeFs`, a `mod` line, one entry in
   `FILE_SYSTEMS`; browsing, properties, per-partition traits and Unpack
   (`fileops/ops/archive/fat_image.rs`: files and folders with the entry's Unix mode,
   symbolic links checked by `symlink_target_safe` as for ZIP, TAR and ISO)
   use it, with the name and link rules for file-system images below.

**Writing into partitions.** A driver that
can write says so with `FsDriver::writable()` and opens a `VolumeWriter`
(create folder, write file, remove, rename, set time, entry, free space,
sync; paths `/`-separated from the volume root) with
`open_writer(Box<dyn VolumeDevice>, len, limits, cancel)` over the device
`volume_manager::write_device` stacks from the volume's layers (a
`PartitionDevice`, a `MappedDevice` for a logical volume, an
`EncryptingDevice` for an unlocked LUKS payload); `DiskFormat` keeps one
writer per file system (by folder) in its `DiskImageWriter`. FAT (`FatVolumeWriter` over `FatWriter`) and exFAT
(`ExFatVolumeWriter` over `ExFatWriter`, `archive/exfat/write.rs`, which
follows `fat/write.rs`) write; ext, Btrfs, NTFS and XFS do not (their volumes are
read-only with `This file system cannot be changed yet`), nor does SquashFS,
which is read-only by design and says so.
The exFAT writer refuses volumes it cannot change safely when it opens
them (VolumeDirty or MediaFailure set, a revision other than 1.0,
main and backup boot regions that differ, an up-case table or allocation
bitmap that is damaged or disagrees with the FAT chains, unknown entries
or vendor secondaries, cross-linked or looping chains) with
`WriteFailure::Refused(reason)`, which the index keeps as a
`VolumeCheck::Refused` and the panel shows as `ReadOnlyReason::Image`.
The allocation bitmap is the source of truth: a file goes into one free
run without a FAT chain (`NoFatChain`) when it fits, else into a FAT
chain; a `NoFatChain` file or folder that must grow first gets FAT entries
for its clusters. Crash ordering: data and bitmap, then FAT, then the
entry set (its File entry made in use last); deleting clears the in-use
bit first and frees the clusters after, so an interruption leaves at
worst lost clusters. VolumeDirty is never set, and PercentInUse is
updated only when the free cluster count changed (0xFF stays).
TexFAT volumes (two FATs and two allocation bitmaps): only the active copy
(`ActiveFat`) is read and checked; every write-back of FAT or bitmap blocks
goes to the active copy and then to the inactive one before the next step
of the order above, so each copy is safe on its own after an interruption.
`ActiveFat` is never switched (the specification leaves TexFAT's
transactions undescribed and calls the inactive copy stale); an inactive
copy that differs at opening is overwritten with the active one before the
first write-back. A volume whose active bitmap marks clusters of files as
free while the inactive one describes them (what the Linux driver, which
writes both FATs but only the first bitmap, leaves on a volume whose second
copy is active) is refused as `UnsafeVolume::StaleActiveBitmap`, with its own
message instead of the damaged-bitmap one.
FAT and exFAT ignore case: `FatWriter` compares names with `fat::same_name`
(the simple, one-for-one Unicode upper-case mapping, as Windows' up-case
table), `ExFatWriter` with the volume's up-case table (`exfat::Upcase`; a
table that does not map every unit is replaced by the standard one, as the
Linux driver does). `ArchiveVfs` looks paths up the same way
(`ArchiveFormat::name_match`, from `VolumeFs::name_match` for disk images;
`names::NameMatch`, `Index::find`): an exact match first, then a component
that matches as the file system does, so `stat` of `big.bin` returns the
stored `BIG.BIN`. Changes go to the path as stored (an overwrite keeps the
existing entry's name; a rename keeps the new name as typed, so case-only
renames work), and the copy and move jobs name the existing entry in their
conflict question (`ops::existing_entry`).

**Encrypted volumes of disk images** (`vdisk/crypt/`; LUKS and complete
BitLocker volumes and encrypted QCOW2 and VDI images also written). Between the
partition table and the file systems sits an optional decrypting layer:

- `SectorCipher` (`decrypt(sector, data)`: one encryption sector in place,
  `sector` the number its IV comes from; `encrypt(sector, data)`, its
  inverse, for writers, with `can_encrypt()`: ciphers that only decrypt are
  never written with; `write_refusal()` names why a volume that can encrypt
  is still not written, `range_refusal(offset, len)` why a range is not) and
  `Decryption` (the cipher with
  its layout: sector size 512–4096, the bytes one IV number stands for —
  512 for dm-crypt and LUKS whatever the sector size, or the sector size for
  "large IV" sectors — and an IV offset). `crypt/cipher.rs` has AES-XTS and
  AES-CBC with `plain`, `plain64` and `essiv:sha256` IVs (`CipherSpec`
  parses cryptsetup names); other formats bring their own `SectorCipher`.
- Above a partition: `DecryptingReader` is `Read + Seek` over the decrypted
  payload of a volume, so the decrypted volume goes to `identify_with` and the
  `FsDriver`s unchanged (`vdisk_format::volume_bytes`).
- Inside a container: `Disk::with_decryption` makes `DiskReader` decrypt
  `Backing::Image` extents with IV numbers counted from the start of the
  logical disk (`Backing::Zero` stays zeros, compressed chunks fail);
  extents must cover whole sectors. Containers do not call it themselves:
  they use the container unlock hook below.
- **Container unlock hook** (whole encrypted images: QCOW2 LUKS and legacy
  AES, VDI encryption). `Container::open` needs no password:
  a container whose data is encrypted reads its key store's header and
  returns its disk *locked*, `disk.locked(Arc<dyn crypt::LockedImage>)`.
  `LockedImage` has `name()` (`LUKS1`, `AES`, `AES-XTS-256`), `header_digest()` (the
  `KeyCache` id), `iv_numbers()` (`IvNumbers::Logical`: from the start of
  the logical disk; `IvNumbers::Image`: the encrypted bytes' own image
  offset, QEMU's "physical offsets" of LUKS in QCOW2), `facts()` (for
  diagnoses), `note()` (the preview flag when the container's header does
  not say it, VDI) and `unlock(disk, image, password, cancel) -> Decryption`
  (`UnlockError::WrongPassword`; a format without a key check reads the
  disk decrypted with `crypt::looks_decrypted`: a partition table, a boot
  sector signature or a file system, else the password is wrong). A locked
  disk is read-only (`IMAGE_WRITE_MESSAGE`) and its `DiskReader` refuses to
  read image data; `Disk::unlocked(decryption)` gives the readable disk,
  writable as its container said (`Disk::writable`; see "Writing into
  encrypted images" below). Users: `DiskFormat::index` opens the disk with
  `vdisk::open_disk_with`, unlocks a locked one (`unlock_image`: the
  `KeyCache` entry for the image location and the lock's digest, else the
  builder's password, else `password_error` naming the image, exactly like
  a bare LUKS image) and goes on with `DiskImage::from_disk`, keeping the
  unlocked disk in its state, so every later read (lazy partition folders,
  quick view and F3 of members, copying out) decrypts with the session's
  key; `DiskImage::open_with` refuses a locked disk
  (`crypt::locked_refusal`, `Category::Encrypted`); the image summary
  (quick view, Metadata) shows a locked image's header facts and its flag
  ("Encrypted (LUKS)") without asking; Unpack and Test unlock it
  themselves (`fileops/ops/archive/fat_image/unlock.rs`: password through
  `JobCtx::volume_password`, i.e. `JobQuestion::VolumePassword`, with the
  session's remembered password first and a "Skip this volume" answer; the key
  goes into the same `KeyCache`). Members count as encrypted (the index needs the
  password), so no thumbnails are made of them. **A new container format
  with encryption**: parse and check the key store in
  `Container::open`, implement `LockedImage` for it (its `SectorCipher` if
  needed), return `disk.locked(…)`, and add `Encrypted (…)` to its
  `container_info` notes (or return it from `LockedImage::note`); nothing
  else changes.
- `EncryptedVolume` (registered in `crypt::ENCRYPTIONS`, asked by
  `identify_with` before the file-system drivers, since a BitLocker To Go
  volume starts with a FAT32 boot sector; `bare_volume` makes raw
  images accept a bare encrypted volume): `identify` names it (`LUKS2`) and
  the volume becomes `FileSystem::Encrypted` (folder "Partition 2 – LUKS2 –
  20 GiB", file system text "encrypted (LUKS2)", no refusal); `open` reads
  and checks the header into a `LockedVolume` with `payload()`,
  `header_digest()` and `unlock(volume, password, cancel) -> Decryption`
  (`UnlockError::WrongPassword`, or a `DiskError` with the reason).
  `crypt/luks.rs` is LUKS1/LUKS2; `crypt/bitlocker.rs` is BitLocker
  (Windows 7 and later, To Go): the three FVE metadata blocks (the first
  whose CRC-32 matches), VMKs protected by a password or recovery password
  (SHA-256 stretched 2^20 times, checked for cancellation) or a clear key,
  AES-CCM for VMK and FVEK, sectors in AES-CBC, AES-CBC + Elephant or
  AES-XTS. `EncryptedVolume::facts` gives the diagnosis and summary facts
  (version, method, key protectors, encrypted size); `LockedVolume::needs_password`
  is false for a clear key, so the volume opens without asking. A
  `SectorCipher` that `moves_sectors()` maps each logical sector through
  `placement(offset)` (`Placement::Encrypted(at)`, `Plain(at)` or `Zero`):
  BitLocker reads its first sectors from the moved boot sectors, shows its
  metadata areas as zeros and leaves sectors past the encrypted size plain;
  `DecryptingReader` re-reads moved sectors and decrypts each with the IV of
  where it is stored. Constants with the refusal reasons
  (`DAMAGED_HEADER`, `luks::DETACHED_MESSAGE`,
  `REENCRYPTION_MESSAGE`, `NO_KEYSLOT_MESSAGE`, `cipher::UNSUPPORTED_CIPHER`,
  `kdf::UNSUPPORTED_KDF`, `KDF_TOO_COSTLY`, …) are `n_!` texts other code may
  match or show; header and key-derivation refusals are
  `DiskError::Refused` with `Category::Encrypted` (`crypt::refused`), so
  `DiskFormat` turns them into a diagnosis (`vdisk::diagnose`, with the LUKS
  version and cipher facts) before any password is asked for.
- Thumbnails: `ArchiveVfs::is_encrypted_member` is true for every member of
  an unlocked volume (its subtree index needs a password), and the thumbnail
  service checks again after opening a member (the open may have indexed the
  image with a cached key), so nothing decrypted reaches the thumbnail cache.
- Password flow (the archive one): an encrypted partition is a deferred
  folder of `DiskFormat`; indexing it (`index_deferred`) unlocks the volume
  with the folder's password (`IndexBuilder::password` of a subtree builder:
  `ArchiveVfs::load_deferred` passes the password remembered for the folder's
  location) or fails with `IndexBuilder::password_error`, which names the
  folder (`archive` = the partition folder location). The panel, the viewer
  and the job queue then ask as for an encrypted archive;
  `ArchiveVfs::check_password` recognises a deferred folder and indexes it
  with the password (`check_folder_password`), so the dialog's worker thread
  runs the key derivation, cancellable through the dialog. A bare encrypted
  image is unlocked by `index` with the image's password. Either way the
  index is marked as needing the password (`mark_password_used`). Unlocked
  keys are cached in the `KeyCache` of `ArchiveVfs` (by image location,
  volume region and header digest; bounded, in memory only) so a re-indexed
  image does not run the key derivation again; "Forget archive passwords"
  (`forget_passwords`) clears it, drops the indexes and the unlocked folders.
- Encrypted folders of a file system (fscrypt on ext4): a scan emits the top
  folder of an encrypted tree it can unlock as a `VolumeEntry` with
  `locked` set, not entered; `DiskFormat` adds it as a deferred folder
  inside the partition's deferred folder (key `FOLDER_KEYS + inode`, nested
  deferred folders resolved up to `MAX_DEFERRED_DEPTH`). Indexing it
  (`index_folder`) asks the driver for the folder's lock
  (`VolumeFs::folder_lock` → `crypt::fscrypt::LockedFolder`, its
  `header_digest` and `unlock(password, cancel) -> FolderKey`), unlocks it
  with the folder's password (or `password_error` naming the folder), and
  indexes the view `VolumeFs::open_folder` returns: a file system listing
  the tree with real names and reading files decrypted. Folder keys are
  cached in `FolderKeys` of `ArchiveVfs` (by location and digest, bounded,
  in memory only; `forget_passwords` clears them). Unpack and Test unlock
  the locked folders they meet through `JobCtx::volume_password`
  (`fileops/ops/archive/fat_image/unlock.rs`, `unlock_folder`). `crypt/fscrypt/`
  holds the format: contexts and policies (`Policy::check` mirrors the
  kernel's checks; other modes are refused naming them), the v1 (AES-ECB)
  and v2 (HKDF-SHA512) key derivations, AES-256-XTS contents with the
  `IV_INO_LBLK_64`/`_32` IVs, AES-256-CTS-CBC names, the kernel's no-key
  names, and (`protector.rs`) a bounded protobuf reader of the `fscrypt`
  tool's `/.fscrypt` records (at most 64 KiB each, 64 wrapped keys, 16
  protectors; Argon2id costs checked by `KdfLimits`, HMAC-SHA256 checked in
  constant time before a wrapped key is used). The ext driver
  (`ext/crypt.rs`) reads contexts and decrypts by data unit.
- Security: keys live in AES key schedules (`aes` with `zeroize`) and
  `Zeroizing` buffers; `Debug` of ciphers, KDF parameters, headers,
  `Decryption`, `KeyCache` and `DiskReader` shows no key material, and no
  error text holds any. Key derivation is bounded by `kdf::KdfLimits`
  (PBKDF2 at most 2^26 rounds, checked for cancellation every 4096 rounds;
  Argon2 at most 4 GiB and half the available memory, 1024 passes, 64 lanes,
  memory × passes at most 32 passes over 4 GiB — Argon2 cannot be
  interrupted once started, so cancellation is seen after it); a header
  above the limits is refused with the reason before any password is asked
  for (keyslots above them are skipped, and a password that opens none of the
  others is refused with that reason rather than called wrong). LUKS1 and
  LUKS2 headers are parsed with every offset and size checked against the
  volume: LUKS2 header sizes from the fixed list (JSON at most 4 MiB), both
  copies with their SHA-256 checksums (the valid one with the higher
  sequence number), key material at most 4 MiB per keyslot, at most 32
  keyslots, salts and digests at most 1 KiB; the master key digest is
  compared in constant time. Nothing is written to the image or to disk.
- Crates (all in `lcmd-core`'s dependencies already, so the QCOW2,
  BitLocker and VirtualBox readers change no lock file): `aes` (also plain
  AES block encryption: ECB, BitLocker's sector keys and Elephant diffuser),
  `xts-mode`, `cbc`, `ccm` (BitLocker's AES-CCM key protectors), `hmac` and
  `pbkdf2` (PBKDF2; `kdf::pbkdf2` is the cancellable one), `sha1`/`sha2`
  (also BitLocker's SHA-256 key stretching), `argon2`, `serde_json` (LUKS2
  metadata; VirtualBox `.vbox` files are XML: parse them with a small bounded
  reader), `base64`, `zeroize`.
- **Adding an encryption format:** a volume format (LUKS, BitLocker) is a new file
  in `vdisk/crypt/` implementing `EncryptedVolume` and `LockedVolume` (and its
  `SectorCipher` when AES-XTS/CBC with dm-crypt IVs does not fit) and one
  entry in `ENCRYPTIONS`; a container format uses the container unlock
  hook above (`vdisk/qcow2.rs`, `LuksLock` and `AesLock`, and
  `vdisk/vdi_crypt.rs` are the examples).
  Fixtures: `cryptsetup reencrypt
  --encrypt` encrypts a file in place without device mapper or root (see
  `fixtures/vdisk/generate.sh`), so the payload is not encrypted by lcmd;
  encrypted QCOW2 fixtures are made and read back by `qemu-img`.
  BitLocker fixtures come from `fixtures/vdisk/bitlocker_make.py` and are
  checked with `dislocker-file` and `cryptsetup bitlkDump`/`--test-passphrase`.
- QCOW2 encryption (`vdisk/qcow2.rs`): crypt method 2 (LUKS) needs the full
  disk encryption header extension (0x0537BE77: offset and length of a LUKS1
  header in whole clusters of the image, after the header cluster, outside
  the L1 table), whose header `crypt::luks` reads through a `VolumeReader`
  over that range; QEMU counts its IVs from the image offset of the
  encrypted bytes. Crypt method 1 (legacy AES): AES-128-CBC, `plain64` IVs of
  the logical 512-byte sector, the key the first 16 bytes of the password
  (up to a NUL) padded with zeros, no key check. Refused with items: other
  crypt methods, a missing or damaged extension, LUKS2 or LUKS headers
  `crypt::luks` refuses (with the header's cipher facts), backing files (as
  for every image), compressed clusters (QEMU never writes them into
  encrypted images; the L2 tables are scanned when the image is opened, at
  most 64 MiB of them, and the reader refuses any found later).
- VDI encryption (`vdisk/vdi_crypt.rs`, after VirtualBox's
  `Storage/VDKeyStore.cpp`, `Storage/VDFilterCrypt.cpp` and the media
  registry of `Main/xml/Settings.cpp`; the module docs say what comes from
  where): a VD filter, not part of the VDI, whose header has no flag for
  it. The key store (base64 of a 250-byte `VDKeyStore`) is the
  `CRYPT/KeyStore` property of the base medium in the machine's `.vbox`
  file: `VdiContainer::open` looks up the header's UUID in the `.vbox` files
  of the image's folder, else of its parent folder (`Siblings::parent`,
  `names_ending_with`, `read_small`: at most 8 files of at most 4 MiB per
  folder, regular files only), with a small bounded XML reader
  (`parse_machine_file`: no dependency, nesting at most 64, entities
  decoded, document type subsets refused). The DEK is PBKDF2 (SHA-1/SHA-256)
  of the password, AES-XTS-decrypted with a zero IV, checked against the DEK
  digest (so wrong passwords are reliable); the data is AES-XTS-128 or -256
  with `plain64` IVs of the logical 512-byte sector (`IvNumbers::Logical`).
  Unallocated blocks read as zeros (VirtualBox decrypts the zeros, which
  gives noise the guest never wrote). Refused with items: key store
  versions, ciphers and key derivations other than these, impossible sizes,
  too many PBKDF2 rounds, and a registration with `CRYPT/` properties but
  no key store. Without a machine file the image opens unencrypted. Fixtures
  come from `fixtures/vdisk/vdi_crypt.py` (VirtualBox is not in the dev
  container), which decrypts its output again by a second code path.
- **Writing into encrypted images** (QCOW2 LUKS, VDI; not legacy AES QCOW2,
  which QEMU only reads any more: `qcow2::AES_WRITE_MESSAGE`). The unlocked
  disk's `Decryption` and `IvNumbers` (`Disk::encryption`) go to its
  `WritableMap` when the writer opens; the key stays in memory (the
  `KeyCache` and the writer), never in a file or a log. Writes in place
  (`DiskWriter`, `write_sealed`): the sectors a write covers in part are
  read and decrypted, changed, and every sector it covers is encrypted with
  its own IV and written back whole (at most 1 MiB per call; the extent must
  start and end on sector boundaries of the image and the encrypted range
  alike, else the write fails). New clusters and blocks: QCOW2
  (`qcow2_write.rs`) encrypts the bytes of a new cluster (zeros, the
  parent's bytes, a copy of a shared cluster decrypted with the IVs of its
  old place) for its host offset, QEMU's IVs for LUKS, and the zeros written
  into zero clusters likewise; compressed clusters fail the write. VDI
  (`AppendMap::sealed` in `append.rs`) overwrites each appended block with
  its encrypted current bytes (zeros or the parent's) before anything refers
  to it, with the logical IVs `VirtualBox` uses; blocks and their places
  must be whole sectors. Metadata stays plain, and the crash-safe order of
  the unencrypted writers is unchanged (encrypted data is still written and
  synced before any table refers to it). Jobs that write into an encrypted
  image whose key the session does not have unlock it first
  (`ops::unlock_archives`: `JobQuestion::Password`, once, again after a
  wrong one; Cancel ends the job before anything is written). Tests decrypt
  the written image and compare it with the same change made on the
  decrypted disk as a raw image (`vdisk/crypt_write_tests.rs`, also
  interrupted at every write), and `qemu-img compare --object secret` and
  `vdi_crypt.py --decrypt` check kept images.
- **Writing into encrypted volumes** (task W1: LUKS1 and LUKS2; task W2:
  BitLocker; formats say so with `EncryptedVolume::writes`, others are
  refused with `ENCRYPTED_WRITE_MESSAGE`). `crypt::encrypting::EncryptingDevice` is the
  decrypted payload as a `VolumeDevice` over the device below it (partition,
  logical volume, whole disk): reads decrypt whole sectors
  (`Decryption::read_at`), writes go through `write_sealed` with offsets
  relative to the payload (partial sectors read, decrypted, merged; every
  sector encrypted with its own IV and written whole, from a `Zeroizing`
  buffer), and a write that would end past the payload fails before
  anything is written, so the header and keyslots are never touched. Ciphers
  that cannot encrypt, or whose `write_refusal()` gives a reason, are refused
  when it is made. A cipher that `moves_sectors()` (BitLocker) is read and
  written through its `placement`: each run of sectors stored one after the
  other goes through `write_sealed` at its stored place with that place's
  IVs, after `range_refusal` checked the whole write (no sector that reads as
  zeros, i.e. a metadata area or the moved header's place; no stored range
  inside a metadata area, which a damaged volume's moved header could point
  to; nothing stored in plain). BitLocker volumes are written only when the
  FVE block's current and next state are both 4 ("encrypted", cryptsetup's
  `BITLK_STATE_NORMAL`) and the encrypted size covers the volume, and no clear
  key protector exists (suspended); otherwise `write_refusal` is
  `ENCRYPTING_`, `DECRYPTING_`, `PAUSED_` or `SUSPENDED_WRITE_MESSAGE`, which
  `UnlockedFs` shows as the folder's read-only reason. The Elephant
  diffuser's encrypt direction runs diffusers A and B backwards (subtracting,
  last word first) in the reverse order of decrypting; tests re-encrypt every
  sector of the fixtures (made by `bitlocker_make.py`, independently) and
  round-trip every method.
  `write_device` stacks it like the reader stacks `DecryptingReader`:
  `[Decrypted]` (a LUKS partition or bare image, also inside an encrypted
  container image), `[Logical, Decrypted]` (LUKS on a linear or striped
  logical volume) and `[Decrypted, Logical, Region]` (a logical volume in
  LUKS; `MappedDevice::over` maps onto any device). The key: an unlocked
  volume's file systems are known from its folder's index (`UnlockedFs` in
  `VolumeState::unlocked`, with their write refusal; `LOCKED_WRITE_MESSAGE`
  before it was unlocked), and the writer takes their layers, with the
  `Decryption`, from the folder's own state (`Scans`), handed to it before
  every change by `ArchiveWriter::enter_folder` (`WriterContext::folder` when
  it opens; a bare volume's are `DiskState::root`). So the writer never asks
  for a password and never keeps a key the index did not have; kept writers
  that hold keys (`ArchiveWriter::holds_keys`) are dropped by
  `ArchiveVfs::forget_passwords`. Jobs unlock the folder first
  (`ops::unlock_archives` lists a destination or source folder whose entry
  is encrypted, asking once). LUKS2 with integrity or a reencryption in
  progress is refused when it is opened, so never written. Crash safety is
  the file system writer's: a torn write spoils at worst the encryption
  sectors being written (as with dm-crypt, whose 4096-byte sectors are used
  on devices that write 4096 bytes atomically). Tests
  (`crypt/encrypting_tests.rs`, `tests/vdisk_luks_write.rs`) compare the
  decrypted volume with a plain write of the same change, interrupt every
  write, and check kept images with `cryptsetup --test-passphrase`.

**Volume layers and volume groups** (`vdisk/volume_manager.rs`).
A volume manager (LVM2 today) is the plug-in point for volumes made of
pieces of other volumes:

- `VolumeManager` (registered in `vdisk::VOLUME_MANAGERS`): an id, a name,
  the `Recognised` it stands for, `identify` (a strict check of the first
  bytes; `is_bare_volume` uses it too) and `open`, which reads one member
  (an LVM2 physical volume) into a `GroupMember`: its group's `GroupLayout`
  (members by UUID with the start of their data, logical volumes with their
  segments; a segment of another type is a `Refusal` naming it, through
  `unsupported_type`) and the facts for the details page. Members without a
  layout (an LVM2 PV without metadata areas) still count.
- `DiskImage::open` collects the members of all partitions and `assemble`s
  them by group id (the newest layout wins): a group missing a member is
  refused (`Category::Incomplete`, the missing UUIDs as items); every visible
  logical volume becomes a `Volume` of the `Group` hung on each member's
  volume (`Volume::group`), with `layers`: the member's region, any
  decryption, then `Layer::Logical(RegionMap)`, the logical volume's pieces
  (linear runs, striped segments mapped chunk by chunk like dm-stripe) on
  the disk. `layered`/`layered_send` stack them into one `Read + Seek`
  (`Volume::reader`), so file system drivers, the encryption layer and
  another volume manager read a logical volume like a partition. At most
  `MAX_LAYERS` (4) deep; a group inside a logical volume is refused.
  Hidden logical volumes (thin pool metadata and data, RAID images and
  metadata, mirror logs) are not listed; an old-style snapshot (lvm2's
  visible `snapshotN` with a snapshot segment) is listed as its hidden COW
  store, under the store's name, as `lvs` shows it. A group missing members
  is still assembled: only the logical volumes that need a missing member
  are refused, naming it. Likewise a segment the metadata describes in a way
  that cannot be read refuses only its logical volume and those made of it.
- Composed logical volumes (task L2, `vdisk/lvm/compose.rs`): any other
  visible logical volume, and a linear or striped one with a member in a
  sibling image file, is a tree of `Node`s (`Layer::Composed`, read by
  `ComposedReader`), built by `Builder` before anything is listed: each
  logical volume once (shared), self-reference refused as damaged, at most
  `MAX_NESTING` (8) volumes deep, every extent checked against its member.
  `segment.rs` parses the segment types (`SegmentKind`; cache, writecache,
  VDO and integrity refused naming the reason). `raid.rs`: dm-raid
  superblocks (geometry checked against the metadata; reshapes refused;
  legs failed, stale or recovering skipped), raid1 reading the first good
  leg with fallback on read errors, raid0/raid10 striping, raid4/5/6 in
  the md layouts with one (raid6: two, GF(2^8) over 0x11d, in
  `vdisk/parity.rs`) legs rebuilt per stripe; mirrors with their disk log's in-sync bitmap. `thin.rs`: the
  pool's dm-thin metadata (checksummed superblock and B-tree nodes, every
  node checked: block number, counts, sorted keys; depth bounded, a small
  node cache), unmapped blocks zeros or the external origin. `snapshot.rs`:
  the dm-snap persistent COW store (exception table bounded, every chunk
  checked). `sibling.rs`: PVs in other image files of the same folder,
  found like VMDK extents and opened like parent images (plain names with a
  disk image suffix, at most 64 files of a bounded folder scan, regular
  files checked by `inspect`, pinned open; locked images and images with a
  parent skipped), kept only when they carry a wanted PV of the same VG.
  Composed volumes are never written (`write_refusal`).
- `DiskFormat` lists a member as "Partition 2 – LVM2 (vg0)" with a deferred
  folder per logical volume ("root – ext4 – 20 GiB", scanned when entered;
  archive folders defer one level, so the deferred paths are
  `member/volume`, and `OpenContext::inner` tells `open_member` which scan
  a member belongs to). A group found inside an unlocked LUKS volume (Ubuntu's
  LUKS → LVM → ext4) is scanned with that volume, after its one password; a
  LUKS volume inside a logical volume is a deferred folder of its own.
  The list of logical volumes is read-only (`GROUP_WRITE_MESSAGE`).
- Writing (task L3): a logical volume whose layers are its map alone (on
  the disk's partitions), or an encryption layer and its map (inside an
  unlocked LUKS volume, task W1), whose segment
  types its manager writes (`VolumeManager::writes`: LVM2 `striped`, linear
  included; `LogicalFacts::unwritable` names the first other type) and whose
  map is `RegionMap::writable` is written by `DiskImageWriter` through a
  `MappedDevice` on the shared `DiskWriter` (as a partition through a
  `PartitionDevice`). Each write is split at piece and stripe boundaries as
  `RegionMap::locate` reads (`RegionMap::targets`), and every target must lie
  inside one of `RegionMap::bounds` before the first is written: the
  members' data areas (from `data_start` for their extents, clipped to the
  member's region), each without the ranges the manager keeps
  (`GroupMember::reserved`: LVM2's label sectors and metadata areas; a
  member whose data area overlaps one gets no bounds, which refuses its
  volumes). Anything else is refused with `volume_manager::write_refusal`
  (naming the segment type) and `LOGICAL_WRITE_MESSAGE` in the folder's
  read-only reason. Crash safety is the file system writer's and the
  container's, as for a partition.
  Unpack and Test (`fileops/ops/archive/fat_image.rs`) flatten groups into their
  logical volumes, with the same folders.
- LVM2 (`vdisk/lvm/`, after the on-disk format of the lvm2 sources and
  lvm.conf(5)): `label.rs` reads the label (one of the first four sectors,
  CRC-checked), the PV header (at most 8 data and metadata areas) and the
  newest metadata text of each area's circular buffer (it may wrap; its CRC
  checked; a copy marked ignored skipped); `text.rs` is a bounded parser of
  the metadata syntax (1 MiB, nesting 64, 100,000 values; commas in arrays
  optional, as lvm2 accepts); `mod.rs` builds the layout from the copy with
  the highest seqno, every extent range checked against the PV's pe_count
  and size, stripe sizes powers of two, group and volume names limited to
  the characters lvm2 allows (they become folder names). Fixtures come from
  `fixtures/vdisk/lvm_make.py` (no device mapper or root in the container)
  and are checked with `pvck` and `lvmconfig`; it also writes RAID
  superblocks and data in the md layouts, mirror logs and COW stores, and
  thin metadata through `thin_restore` (checked by `thin_check`).

**Member names of archives: the safety model.** Nothing is ever written
under a raw archive name. `lcmd-formats/src/archive/member_names.rs` turns the bytes an
archive stores into a relative path of plain components (`normalize`): only
`/` separates; a leading `/` and a drive (`C:/`) are dropped; `.` and empty
components are dropped; `..` is resolved lexically within the archive, and a
name that would climb out goes under the virtual folder "(outside the
archive)" (`outside_folder_name`, translated); NUL or more than 4096 bytes
skips the member (reported), never the archive. On Unix `:` and `\` are
ordinary characters and names that are not UTF-8 keep their bytes (an
`OsStr` component, written out as stored); on Windows the characters Windows
forbids, trailing dots and spaces and device names are mapped to look-alikes
(`windows_component`, the full-width and control-picture mapping rclone
documents, `_` after a device name) and invalid bytes become `%XX`.
Before that, a format may decode its stored bytes into UTF-8: ZIP does
(`zip_member_name` in `zip_format.rs`, used by the index, Unpack, Test and
the ZIP rewrite of Delete and Pack alike): the UTF-8 flag (bit 11) or a valid
Info-ZIP Unicode Path field (0x7075, CRC-32 of the stored name; the `zip`
crate applies it and sets the flag) keeps the name as UTF-8, stored bytes
that are valid UTF-8 stay as they are, and anything else is decoded with the
DOS code page of `archives.zip_name_encoding` (`ArchivesConfig::zip_code_page`;
`auto` picks one from the interface language that the app registers with
`i18n::set_language`, `CodePage::for_language`). The tables in
`code_page/tables.rs` (128 entries per code page, generated once from
Python's codecs) are checked against glibc iconv (`iconv_reference.txt`);
every table keeps 0x00–0x7F as ASCII and maps no byte 0x80–0xFF below
U+00A0, so decoding never adds or removes a `/`, `\`, `:`, `.` or NUL and the
path keeps its structure (a proptest checks it); a name with a byte the code
page leaves undefined keeps its bytes. The decoded name then goes through
`normalize` and `MemberNames` like any other, and the stored bytes go into
`archive.stored_name`. After decoding, `zip_member_name` turns every `\` into
`/` when the member's "version made by" host is MS-DOS/FAT (0), OS/2 HPFS
(6), NTFS (10, and 11 as Info-ZIP writes it) or VFAT (14)
(`backslash_separates`): Windows PowerShell 5.1 `Compress-Archive` and .NET
Framework's `ZipFile` store `sub\a.txt` with host 0, those systems allow no
`\` in a name, and 7-Zip, Total Commander and Explorer split there too. As
this happens before `normalize`, `..\`, `C:\`, `\\server` and a leading `\`
meet the same rules as their `/` forms; a `\` of a Unix- or macOS-made name
stays a character (7-Zip and Info-ZIP `unzip` agree).
Rewriting a ZIP (`existing_zip_to_temp`) copies kept
members raw (`ZipWriter::raw_copy_file`: name bytes, flag, data, extra
fields), matching the paths to delete or replace by the same decoded and
placed names; a member named by a Unicode Path field is written under that
name with the UTF-8 flag.
Deleting from a TAR (`fileops/ops/archive/tar_delete.rs`) reads the archive once
to find out what hard links lose (`Members`, which follows the data each path
stands for as the index does), writes the new one, and reads that back before it
takes the old one's place: the bytes must be those written, and each member that
stays must stand for the data it had. Members that stay are copied with their
header blocks, extension headers and data; global PAX headers stay in their
places. The first hard link left of a deleted file becomes the file, with that
file's header under its own name (`tar_headers::set_name`; the data waits in a
partial file of its own), and later links lead to it. A link never leads to a
name that was stored again since. Data behind the end marker or the compressed
streams, which nothing would keep, and GNU sparse files whose map goes on in
blocks of its own, which a reader of raw entries does not skip, are refused.
Spanned ZIP archives go through 7-Zip with
`-mcp=<code page>` (honoured by 7-Zip for Windows only).
RAR names in a DOS code page (RAR 2.x and older): 7-Zip for Linux
lists the stored bytes; `tool::parse_slt_listing_bytes` decodes a `Path`
value that is not UTF-8 with the same code page (undefined bytes become
U+FFFD, refused as duplicates when two names then meet) and keeps the bytes
in `Listed::raw_name`, any other non-UTF-8 line makes the listing ambiguous.
The index shows the decoded name (`Member::raw_name`, now bytes, selects the
member with `-i!<bytes>`, `tool::member_name_arg`; a name that is not UTF-8
is never an argument on Windows), and Unpack maps the staged paths the tool
wrote under the stored bytes (and their folders) to the decoded paths
(`staged_names` in `fileops/ops/archive/external.rs`) before the usual checks; a staged name
that is not UTF-8 and not listed is refused. `unrar` for Unix cuts such
names, so a listing made with it is refused when a block header of the
archive (`rar::file_has_dos_names`, a bounded walk of the RAR 1.5–4 headers)
holds a name that is neither UTF-8 nor stored with its Unicode form.
`MemberNames` places the members of one archive in archive order so that no
two share a path: the later one gets ` (n)` (before a file's extension), a
file never becomes a folder or the reverse (the folder is renamed and its
later members follow it), and only TAR replaces a file stored again under the
same name (`replacing`). The index (`IndexBuilder::add`, `add_stored`,
`add_deferred`) and Unpack of TAR, ZIP and ISO images (`placed_member` in
`fileops/ops/archive/names.rs`, `disc.rs`) each feed one `MemberNames` with every member in
the same order, so the paths the panel shows, the paths selected for Unpack
and the paths Unpack writes agree. 7-Zip and unrar write the members into
their staging folder under the names they list, so Unpack of 7z, RAR and UDF
images refuses a listed name that `normalize` has to change
(`external_member`: absolute, `..`, characters Windows forbids) rather than
trusting the tool with it; browsing and F5 read members through the tool's
standard output, by stored name, so these formats refuse a listing that
holds one stored name twice (`IndexBuilder::refuse_same_raw_names`) instead
of suffixing it. Names that differ only in case (`A.txt` and `a.txt`, a
file `B` and a folder `b/`) are distinct members here and meet only on a target
that ignores case, where they are conflicts (next paragraph). Placement is linear in the number of
members: the suffix counter per name and the set of folder renames
(`renamed_dir_targets`) avoid scanning earlier members. Writes still pass `ensure_safe_parent`,
`symlink_target_safe`, `extracted_mode` and the size limits; copying (F5)
writes `entry.name`, one plain component, through `copy_archive_file`. The
index keeps a `NameReport` (counts, the first 1000 names) for the notice when
the archive is opened (`ArchiveVfs::name_report`, `lcmd-app`
`archives/archive_names.rs`) and puts the stored name of a changed member in
`archive.stored_name` ("Name in archive"). `safe_path` stays the strict check
for names written into archives (`location_path`).

**A `\` in the names of packed files.** On Unix it is a character of the name
(`names.rs`: `slashed`, `checked_name`), on Windows the separator. ZIP, TAR and
7z keep it, and GNU tar, bsdtar, `unzip` and 7-Zip give it back; a ZIP member
without any `/` gets a leading `./` (`zip_stored_name`), as libarchive
otherwise takes its `\` for a `/`, whatever system the member was made on.
`backslash_refusal` leaves out, with a line in the job's errors and no question,
what would be a way out where `\` separates (a leading `\`, a drive before one,
a `..` between two), and for the types of plugins every name with a `\`: the
protocol cannot tell whether the format holds it (packer plugins of Total
Commander take it for a separator). A left out folder is left out whole. Unpack
of 7z and RAR and of CD images takes the names as listed too. A ZIP member of
Unix whose name ends in `\` is a file unless its mode says folder
(`zip_member_is_dir`; the `zip` crate goes by the name alone). Tests:
`archive/backslash_tests.rs`.

**Modes of unpacked entries.** A file gets the `rwx` bits of its entry with
the umask applied, never setuid, setgid or sticky (`extracted_mode`). A folder
gets the same, but its owner always has `rwx` (`extracted_folder_mode`), also
when the entry says `0555`, `0` or, as some ZIPs do, the mode of a file:
otherwise the user could neither open nor delete it. Every unpacker sets this
through `MadeFolders` (`fileops/ops/archive/made_folders.rs`) and
`set_folder_metadata`, after the contents and the deepest folder first, and never
through a link. A folder that was there before keeps its mode and time, with an
entry or without. One that is made follows the rule of copied folders
(`FolderAttributes::with_mode`): from the start no more open than its final mode,
and its owner may write. A folder without an entry of its own is made `0700` and
gets the usual mode of a new folder at the end; a later entry for it closes it at
once. A cancelled or failed unpack leaves them that way. Files are written to a
`0600` temporary file. What 7-Zip or `unrar` left in
the staging folder is opened to the owner first (`open_staged_folders`), or it
could be neither read nor removed.

**Members that meet on a target that ignores case** (NTFS, FAT, exFAT, an ext4
or tmpfs folder with case folding). Every extraction path places its members
through one `Conflicts` (`fileops/ops/archive/conflicts.rs`): `destination`
looks at the target itself, never at the platform, so `A.txt` after `a.txt` is
asked about (or handled by the policy) like a file that was there before, and
the answer "Apply to all" is kept there. Folders merge. A file where this unpack
made a folder, a folder where it wrote a file, and a member beneath a link it
made (`A` and `a/x`; links are created last and never followed) fail alone, as a
`JobError`; the same obstacle left by someone else refuses the unpack
(`ensure_safe_parent`, `MadeFolders::add`). Which of the two it is comes
from the folded paths written so far, so a character the target folds and
`fold_name` does not makes the refusal harder, never a write possible.
7-Zip and unrar write into the staging folder before these checks. When that
folder ignores case (`Folding::folds` tries it with a file),
`external_passes.rs` assigns the listed members to passes in which no two names
meet, and 7-Zip extracts each pass into a folder of its own (`-x@`/`-i@` list
files, `-ssc`, `-spd`); without such names there is one pass with the ordinary
command. More than 16 passes, or a member that is reachable but not listed in
the staging folder (the file system folds more than `fold_path`), refuse the
archive before anything is written to the target. `unrar` cannot select by exact
name (without case on Windows, in any folder elsewhere), so such an archive
needs 7-Zip. Reading one member (F3, F5, Quick View) does not go this way: there
`rar::Selections` finds the members that `unrar` for Windows takes for another,
which are then selected by size too and checked against the listed CRC-32, or
refused (module documentation of `rar.rs`). The tests (`conflicts_tests.rs`) run on the real thing on Windows
and on Linux with `TMPDIR` on a tmpfs mounted with `-o casefold` (`chattr +F`);
elsewhere `Folding::Emulated` stands in.

**Names Windows does not allow, in archives of a tool.** The tool would write
such a name (`con`, `dot.`, `a:b`) in its own way or not at all, so it is not
asked to. `listed_member` (`names.rs`) refuses every name that leads out and
marks one that only had to be changed for Windows; if `tool_may_write`
(`external.rs`) finds a marked one, the archive is unpacked as the browser reads
it (`browsed.rs`), with the names, checks and counts of a copy out of the panel.
With links or alternate streams as well it is refused: the browser does not make
those. The files are then read in the order of the archive in one run of the
tool: `7z e -so` and `unrar p` write all files one after the other, and
`tool_pass.rs` in `lcmd-formats` splits that at the listed sizes. Each file must
match its listed CRC-32 before its last bytes are handed out, and more or less
data than listed is an error, so a listing that lies cannot shift one file into
another.

**Copying out of a solid archive.** A copy job (F5, drag, paste) reads the
members itself, in the order of the panel. For a solid 7z or RAR it starts the
same pass for any order (`start_pass_in_any_order`): what the job wants of the
printed data, and has not read yet, goes into an unnamed temporary file, checked
the same way, so the tool runs once. That keeps at most 1 GiB, or half of the
free space of the temporary folder; data of encrypted files stays in memory, at
most 64 MiB. What did not fit is read alone, by name. Encrypted RAR archives and
old volume sets read without `unrar` are always read file by file, as their
listed checksums cannot split the output.

**Symbolic links of archives 7-Zip unpacks** (`external_links.rs`; 7z, RAR,
ZIP in `.z01` parts). 7-Zip 25.01 and later refuse every link with a `..` that
leaves the link's folder, also one that stays inside the archive, and fail. lcmd
does not turn that off (`-snld`): it would let the tool make links nobody has
checked. Instead 7-Zip leaves the links out (`-x@`), their targets are taken from
the listing (RAR 5) or read as the data they are (`x -so -i@`: all in the order
of the listing, split by the listed sizes; more or less data than listed refuses
the archive), checked with `symlink_target_safe` before anything is unpacked, and
the safe links are created in the target after all files. This takes in the
links of Windows (reparse points in a 7z, which 7-Zip would make itself,
junctions with an absolute target included) and hard links to a member that is
itself left out. `decide` settles the fate of every link of the listing before
the tool starts, and `plan_passes` (`external_passes.rs`) what the tool is told:
- links are excluded by name; as 7-Zip takes the name of a link for a folder,
  members beneath a left out link are asked for in a pass of their own;
- when 7-Zip cannot be told a link by name (a `\` or a line break in it on Unix,
  a stored DOS name), it is told instead which members to unpack, and the ones
  it cannot be told are reported as not unpacked;
- `unrar` gets `-ol-` (no symbolic links).
So the tool makes no link that was not accepted, not even in the staging folder;
what is there is still checked, by `lstat`, before it is moved to the target.

**Links inside archives.** `Index::follow` resolves a path with the links of
the archive in it, lexically from each link's folder and against the members
of the index only (never a real file system): a Windows-rooted target, a
missing component, more than `MAX_LINK_HOPS` (40) links or more than
`MAX_LINK_STEPS` (4096) components fail. A link stays inside its link root
(`IndexBuilder::link_root`): `LinkRoot::Archive`, the default for the whole
archive and set for each data track of a CD image, also refuses absolute targets
and those that climb out; `LinkRoot::Volume`, set by
`vdisk_format::add_entries` for every file system of a disk image and for bare
SquashFS images, resolves them as if the volume were mounted at `/`. A
component in another root (another volume, `Snapshots`) fails. `read_dir`, `stat` (all but the last
component) and `open_read` follow links, so a link to a folder can be entered
(its children keep the link's path in their locations) and one to a file
opened; `entry` reports a link as broken when it cannot be followed, and
`to_dir` when it leads to a folder. `follow` is always called on the
archive's outermost index and goes into the deferred folders (partitions,
encrypted folders) that are indexed; `NotIndexed` names one that is not, which
`ArchiveVfs::follow_links` indexes (asking for its password) and tries again,
while a listing shows such a link as not broken. A listing resolves each
target once per folder. The copy job copies a link that leads to a file as
that file and one that leads to a folder, when copied on its own, as that
folder; inside a folder being copied, links to folders are skipped and
reported (`archive_entry_not_copied`), so copying ends. TAR hard links to a
regular file stored before them are indexed as that file
(`IndexBuilder::hard_link_member`).

**Errors inside a folder being copied** (every kind of source). An entry's own
trouble is asked about for that entry and the folder goes on
(`concerns_entry_only`): an error met while reading the source (the copy code
marks the side in `CopyDest`, it does not compare messages) when the folder
being copied can still be looked up and the error does not say that the
connection is gone; for members of archives and disk images, an error that
names the member. Everything else (target full, read-only or gone, cancelled,
sign-in) ends the folder and is asked about once, for the whole source. A
server-side copy does not say which side failed, so the source is read to find
out. The scans that plan a job pass over folders they cannot read.

**Names and links of file-system images (a different rule from archives).**
An archive is a file someone made to be unpacked: its member names are made
safe as above, a path that is unsafe or taken twice refuses it, and only links
that lead out are left out (next paragraph). A file
system in a disk image is a copy of a real volume, and a system root holds
such entries legitimately (`/etc/localtime` is an absolute link; systemd
names units `dev-disk-by\x2duuid-….swap`). Refusing them would make most
root partitions unreadable, so for entries of a `VolumeFs` (every driver in
`FILE_SYSTEMS`, through `vdisk_format::add_entries` and `fat_image`, not per
driver):
- browsing lists every name: `IndexBuilder::add_volume_entry` checks names
  with `safe_volume_path`, where `\` and `:` are ordinary characters and only
  `/` separates (still refused: `..`, an absolute path, NUL, paths over
  4096 bytes, non-UTF-8 after the driver's lossy conversion); lookups use
  `lookup_path`, which accepts such components (a strict archive never
  indexes them, so they find nothing there). On Windows, where a path
  component cannot hold `\` or `:`, such entries are left out of the listing;
- links are listed with their target and followed inside their volume
  (`LinkRoot::Volume`, above); browsing does not use `symlink_target_safe`,
  which decides only what Unpack recreates;
- Unpack and Test never fail because of such an entry: `checked_entries`
  leaves out links whose target `symlink_target_safe` refuses, and skips
  everything beneath a link, and names the platform cannot hold (Win32 name rules on Windows),
  and a name the target folder refuses when it is created (`InvalidInput`
  or `InvalidFilename` for exactly that path, e.g. `:` on a FAT mount) is
  skipped with what is beneath it. Both end the job as `Outcome::Partial` with
  their locations ("Unpack incomplete: 1 unsafe link left out (localtime);
  1 skipped (a:b)"); Test reports the same entries. The checks that
  protect the target folder (`ensure_safe_parent`, `MadeFolders::add`,
  `extracted_mode`, the size and entry limits, duplicate paths) still fail the
  job, as for archives.

**Links that lead outside (every format).** An unsafe link, symbolic or hard,
is not created and everything else is unpacked; nothing is asked. One function
decides, `left_out::link_target`: a target that is empty, not UTF-8, has a NUL
or is longer than `MAX_LINK_TARGET_BYTES` is unusable, and `symlink_target_safe`
must accept it (on Windows also as it is written there). The extractors give
what it refuses to `Conflicts::links` (`LinksLeftOut`), and the job ends as
`Outcome::Partial` with `links: LeftOutLinks`: the location in the archive and
the target as the reason of the first `MAX_LISTED_LINKS` (1000), and the count
of all, so that a million bad links take no memory.
- A path of a left out link is free: members below it go into an ordinary
  folder. A link that was in the destination before is never followed
  (`ensure_safe_parent`).
- A TAR hard link to a left out link, or one that is absolute or climbs out, is
  left out as well. Of several copies of a member in a TAR only what became of
  the last one is reported.
- F5 out of an archive reports a link that leads out of it in the same way
  (`leaves_archive`); in a disk image such a link is an entry that cannot be
  followed, as before.
- A move removes no source that has left out links.
- Test does not mention them for archives: the data is intact. For disk images
  and bare file systems it lists them, as it does the other entries that
  Unpack skips.
Tests: `left_out_tests.rs` (TAR, ZIP, ISO), `external_links_tests.rs` (7z, RAR),
`lcmd-core/tests/squashfs.rs`, `lcmd-plugin/tests/archives.rs`.

**Laziness.** `DiskImage::open` reads the container's headers and block
table, the partition table and the first bytes of each partition (to name it:
"Partition 1 – FAT32 – 512 MiB"); it opens no file system. `DiskFormat::index`
adds each browsable partition folder with `IndexBuilder::add_deferred`: the
generic archive index (`archive/index.rs`) keeps such a folder's contents in
an index of its own, built by `ArchiveFormat::index_deferred` the first time
the folder is listed or a path inside it is looked up (`ArchiveVfs::resolve`;
stat of the folder itself does not build it), once (other callers wait),
with its own `max_entries` and size limits and with cancellation. It is kept
inside the archive's cached index, so it is invalidated with it; a damaged
file system (an invalid-archive error) is kept as the folder's reason while
cancellation and I/O errors are not. What the subtree build keeps with
`IndexBuilder::set_state` reaches `open_member` as
`OpenContext::subtree_state`, and `ArchiveFormat::traits_at` gives the
partition's traits to `ArchiveVfs::info`. A disk without a partition table is
scanned when opened. User-visible paths are unchanged
(`Location::Archive` with the partition folder as first component).

The containers with a signature (VDI, QCOW2, VHD, VHDX, VMDK) are asked before
`FatFormat`, raw disks after it (a FAT boot sector also ends with the MBR signature), so each `.img`
kind wins only on its own content; `Probe::tail` holds the footer of fixed
VHDs. Partition folders carry a `PartitionMember` (the `archive.partition_*`
and `archive.file_system` properties, and the reason why an unreadable
partition cannot be listed).

**Fixtures.** Besides images synthesised by the tests
(`tests/support/vdisk_builder.rs`, `fat_builder.rs`), small images made with
real tools (`qemu-img`, `parted`, `mkfs.*`, `mtools`, `ntfscp`) live in
`crates/lcmd-formats/tests/fixtures/vdisk/`, zstd-compressed, made by its
`generate.sh` (one function per fixture) and listed in its README;
`tests/support/fixtures.rs` (`fixtures::vdisk(name)`) decompresses them, so
tests never need the tools. Every reader also gets corruption proptests
(random edits never panic, never allocate by declared sizes).

Disc images are stored, not compressed: `IndexBuilder::add_stored` lets a
member, and all members together, be as large as `max_compression_ratio` times
the image (sparse files of disk images; shared extents cannot multiply what
copying out writes); the optional caps of the user count as at least the image
size there (see "Browsing size limits" below). Rock Ridge symbolic links,
like those of TAR and ZIP (below), are held as `Member::link_target`: they are listed as
`EntryKind::Symlink` (broken when `symlink_target_safe` refuses the target),
never opened, never copied by the copy engine, and recreated only by Unpack
(`fileops/ops/archive/disc.rs`) when the target stays inside the target folder.

**Links and special files of TAR and ZIP archives.** Browsing lists them
instead of refusing the archive (a `.tgz` of a system tree has device files
and hard links). For Unpack see "Links that lead outside" above.
- Symbolic links get `Member::link_target`. A TAR target comes from the
  header, a GNU long-link or a PAX `linkpath` header (each at most
  `MAX_HEADER_BYTES`, read by `tar_headers`); a ZIP target is the member's
  data, read during indexing only for unencrypted stored or deflate members of
  at most `MAX_LINK_TARGET_BYTES` (4 KiB, CRC-checked). A target that is
  longer, not UTF-8, contains NUL or could not be read is kept empty
  (`IndexBuilder::link_target`), and an empty target is shown as a broken
  link, as is one `symlink_target_safe` refuses.
- Hard links (TAR), devices, FIFOs, sockets and unknown entry types become
  `Member::special` (`SpecialFile::HardLink`, `SpecialFile::Other`, …),
  `EntryKind::Special`. A hard link is deliberately not resolved to the
  member it names: it keeps no offset, so no read can reach that member's
  data (or anything else) through it, and a link to a missing member, to
  itself or out of the archive is just another listed entry.
- Neither is ever opened (`open_member_reader` refuses them with a
  translated reason, and the TAR and ZIP `open_member` refuse them too), so
  previews, the viewer, thumbnails, search and nested archives never read
  them. The copy engine skips them inside a copied folder, each reported as
  not copied (the job ends `Outcome::Partial`, like Unpack of disk images
  skipping unsafe links), and refuses one copied on its own
  (`archive_entry_not_copied` in `fileops/ops/transfer.rs`). Their names pass `builder.add`
  and their declared sizes count against the limits like any member. The
image's volume label is kept with the index (`ArchiveVfs::volume_label`) and
shown in the panel's space line.

**CD images** (`archive/cue/`, `CueFormat` in `cue_format.rs`). A CUE sheet
is parsed by `cue::sheet` (at most 1 MiB, UTF-8/UTF-16 with a BOM, else
Windows-1252; at most 99 tracks in ascending order, every track with an
`INDEX 01`, index positions strictly ascending per file, known modes and file
types); `cue::layout` turns it into `Track`s (file, byte start, whole sectors)
from the track files' sizes, following the sector size of each mode (a track
runs from its `INDEX 01` to the next index of another track in the same file,
or the file's end; pregaps are left out) and refusing tracks beyond their
file. `cue::Sectors` is `Read + Seek` over the payload of a track's sectors
(2048 bytes of user data at offset 0/8/16/24 by mode, or 2352 bytes of audio,
byte-swapped for `MOTOROLA`), reading up to 32 sectors at a time. The data
track's file system is indexed by `iso_format::index_volume` over that reader
(shared with `IsoFormat`; `open_volume_member` reads its members), so ISO
9660, Joliet and Rock Ridge behave as for `.iso`; UDF in BIN files is refused
(UDF goes through 7-Zip, which needs a plain image). Layout: one data track
and nothing else is shown at the root; otherwise each data track is a
deferred folder `Track NN` (indexed on first use, its failure kept as the
folder's reason) and each audio track a `Track NN.wav` member (`Member::aux`
marks it, `Member::offset` is the track) whose stream is a generated WAV
header chained with the track's audio. Track files are opened through
`vdisk::Siblings` (plain names only; `open_ignoring_case` for names in another
letter case; the `.bin` named like the sheet when the sheet's only file is
missing); a sheet inside another archive is refused, since its track files
cannot be looked up there. `IndexBuilder::allow_stored` raises the stored-size
limits to the track files' total, as members are not in the sheet itself.
The index is cached under the sheet's fingerprint; each track file's size is
checked whenever it is opened. `archive/bin` is a raw CD image without a
sheet (sync pattern and a Mode 1/2 header in the first sector): one data track
over the whole file, which also works inside other archives;
`is_archive_file` opens `.bin` files only when `cue::probe_raw_file` finds an
ISO 9660 volume in them. Unpack and Test of CD images (`fileops/ops/archive/browsed.rs`)
walk the job's `ArchiveVfs` listing and read members through it, with the
usual extraction checks, so they produce exactly what the panel shows.
Fixtures from `genisoimage` converted to raw sectors live in
`tests/fixtures/cue/` (`generate.sh`, README).

`ArchiveVfs::info(location)` returns the format's kind and label, caps `READ`
only (members are streams: seeking back re-reads them, so no `SEEK`),
`read_only: Some(Format)`, the format's traits and its property descriptors.
Traits: case-sensitive POSIX names without `\` and `:` and no per-name length
limit; real directories (directories the archive only implies, as parents of
members, are listed like stored ones, without metadata); dot-prefix hidden;
ZIP: POSIX permissions, 2 s mtime resolution (DOS times); TAR and 7z: POSIX,
1 s; RAR and single compressed files: no permissions, 1 s. Before an archive is indexed
the format comes from its first bytes (local archives) or from its name
(archives inside archives, which would have to be decompressed); afterwards
from the cached index.

Entries carry the metadata the index already has as properties, built when an
entry is created (the index keeps compact `Member` records with interned
strings and owners): `archive.compressed_size`, `archive.method` (`stored` or
`deflate` for ZIP, the codec for single compressed files), `archive.crc32` and
`archive.comment` (ZIP); `unix.mode`, `unix.uid`, `unix.gid`, `archive.user`
and `archive.group` (TAR, from the ustar/GNU header; PAX owner overrides are
not applied); `archive.encrypted` (RAR, 7z); for 7z `archive.method`,
`archive.crc32`, `unix.mode` (when the archiver stored Unix permissions) and
`archive.compressed_size` only for members alone in their solid block (7-Zip
reports a block's packed size on its first member). `unix.mode` (also stored by
ZIP and 7z) is
a property only: `Attrs::unix_mode`/`uid`/`gid` stay unset, so copying out of
an archive never applies permission bits from untrusted data
(`Entry::property` falls back to the extras for standard keys whose field is
empty).

External tools are run through `archive/tool.rs`, shared by RAR and 7z: tool
discovery on `PATH`, `ToolStream` (standard input closed, the process killed when
the stream is dropped or the job cancelled, the exit status checked before the
last byte is returned), bounded listings, the 7-Zip `-slt` parser (each
safety-relevant key once per record; links, devices, FIFOs, sockets and anti-items
flagged) and the 7-Zip command lines: `-p` (an empty password, so encrypted headers
fail instead of prompting), paths after `--` with a `./` prefix when relative, and
members selected as `-i!name` with wildcards off (`-spd`), so names starting with
`-` or `@` are never switches or list files. `SevenZipFormat` adds `-t7z` (no
format guessing, no joining of split volumes), `-ba` and `TZ=UTC` (7-Zip prints
local times) and refuses `name.7z.NNN` volumes.

To add a format (e.g. another format through an external tool, like
`SevenZipFormat` in `archive/seven_zip_format.rs`):

1. Implement `ArchiveFormat`: `kind()` (`archive/<id>`), `label()` (sentence
   case), `suffixes()`, `detect()` (prefer signatures; names only to
   disambiguate) and `access()`: `Reader` for formats parsed in-process (a
   seekable reader of the container; works for archives inside archives) or
   `LocalPath` for external tools (local archives only; nested ones are
   refused with `nested_message()`).
2. `index(input, builder)`: add every member with `IndexBuilder::add(raw_name,
   Member { … }, compressed)`. `add` places the name with `MemberNames`
   (see "Member names of archives"), the entry/total size and
   compression-ratio limits, the tree size limit and cancellation. The format
   adds its own checks: refuse links and special files, unsupported methods
   and inconsistent headers; for tool output also control characters and
   ambiguous records, as `lcmd-formats/src/rar.rs` does. Bound every read of untrusted
   input (`builder.output_limit()`), map errors with `builder.parse_error` or
   `read_error`, and keep per-archive state (e.g. the tool that listed the
   archive) with `builder.set_state`.
3. `open_member(input, member, context)`: a stream of the member's data from
   its start. `ArchiveVfs` bounds it to `member.size`, fails short streams,
   checks `member.crc32` when set, refuses `member.encrypted == Some(true)`
   with `encrypted_message()`, checks that the archive did not change and
   re-opens the member to seek back.
4. `traits()` (start from `archive::archive_traits`) and `properties()`
   (`archive::property_descriptors(&[…])` with the `archive::keys` and
   standard keys the format fills).
5. Register it: built-ins in `archive::builtin_formats()` (then
   `is_archive_name` knows its suffixes), or at run time with
   `ArchiveVfs::with_format` / `VfsRegistry::add_archive_format` (asked before
   the other formats, replacing one of the same kind, kept across
   `set_archives_config`).
6. Tests: detection, info, properties and hostile input in
   `lcmd-formats/src/archive/tests.rs` (`TestFormat` there is a minimal example), and the
   read-only conformance checks (`tests/archive_conformance.rs` with
   `tests/support/read_only_conformance.rs`).

Writing archives is not part of `ArchiveFormat`: packing, unpacking and
archive updates are jobs in `fileops/ops/archive/` with their own extraction checks.

**Unpack and Test size limits** (`Limits` in `fileops/ops/archive/limits.rs`). There is no
absolute size cap (a 7 GB member of a Windows installation image, a 10 GB TAR
unpack). Zip bombs are bounded by the archive's own size instead: what it
unpacks to may be at most `MAX_RATIO` (1000) times the archive file, checked
for the declared sizes before anything is written (each ZIP member against its
compressed size; the selected members together, TAR hard link copies
included, against the archive file: this catches ZIP members whose data
overlap; the listing of 7-Zip and unrar; disc and disk images against the
image), and for a decompressed TAR stream while it is read (`Budgeted`:
headers, members that are not selected and data after the end are declared by
nothing). `write_extracted` writes no member past its declared size (the
temporary file is dropped), and the files 7-Zip or unrar leave in their
staging folder are copied out no larger than the listing declared. Before
writing, `ensure_free_space` refuses when the destination's volume (through
`PlatformServices::free_space`; a volume reporting no size is not checked)
has less room than the declared total of the selected members (`Unpack::plan`;
for 7z, RAR and UDF after listing, with the staging folder's needs too).
The ZIP symlink target read is capped at `MAX_LINK_TARGET_BYTES` (64 KiB).

**Browsing size limits** (`IndexBuilder::check_sizes`, `add_stored`,
`output_limit` in `lcmd-formats/src/archive/index.rs`, from `ArchivesConfig`). The same
principle: no absolute size cap by default (a Windows 7 DVD lists its
`install.wim` above 1 GiB, a Blu-ray image more than 4 GiB in total). A member
is bounded by `max_compression_ratio` times its compressed size (where the
format has one, otherwise the archive size), all members together by the ratio
times the archive size, stored members of disc and disk images likewise against
the image, and a compressed TAR stream (headers included) decodes to at most
the archive size times the ratio (`Bounded`). The ratio budgets never go
below the old default caps (`MIN_MEMBER_ALLOWANCE` 1 GiB for stored members,
`MIN_TOTAL_ALLOWANCE` 4 GiB in all): a VMDK descriptor, a differencing image or
a first volume of a few hundred bytes has its data in other files, and nothing
that listed before is refused now. `max_entries` and
`max_nested_depth` stay. `max_entry_bytes` and `max_total_bytes` are optional
caps of the user (0, the default, is none; `entry_cap`/`total_cap`), refused
with a reason that names the setting; config version 6 turned the old saved
defaults (1 GiB, 4 GiB) into 0. The index keeps metadata only: no reader
allocates by a member's declared size while listing (format structures have
their own fixed bounds), and previews keep `max_preview_bytes`.

#### Adding a file-system backend

`VfsRegistry` (`lcmd-core/src/vfs/registry.rs`) is the plug-in point: it routes
each `Location` to a backend without knowing remote or virtual backends
itself. It is `Clone` (clones share the routes), thread-safe, and `resolve`
only takes a read lock and clones an `Arc`. Resolution order:

1. an **exact registration** for the location (`register(location, vfs)`),
   whatever its variant; registering a location again replaces its backend,
   `unregister(&location)` removes it;
2. by variant: `Local` → `LocalVfs`; `Archive` → `ArchiveVfs` (its formats and
   configuration: `add_archive_format`, `set_archives_config`, `archives()`);
   `Remote` → the **scheme provider** of the URI's scheme (`register_scheme`,
   case-insensitive), else the **fallback remote** backend if it accepts the
   scheme (`set_fallback_remote(vfs, RemoteSchemes::Only(..) | Any)`;
   `set_remote(vfs)` is the `Any` form);
   `Virtual` → the provider of the longest matching **id namespace prefix**
   (`register_virtual_namespace("results:", vfs)`);
3. otherwise **`UnsupportedVfs`**: every operation fails with
   `VfsError::Unsupported`, `info()` has kind `unsupported`, no capabilities
   and a label naming the scheme ("“foo:” locations are not supported").
   A `Remote` or `Virtual` location never reaches `LocalVfs`.

`schemes()` lists the schemes with a backend (providers plus the fallback's
list) and `handles_scheme(s)` tests one, so the UI can reject an unknown URI
scheme; `vfs::error_message(vfs, location, error)` turns the `Unsupported`
error of `UnsupportedVfs` into its reason (the panel's listing error uses it).
The app registers `GioVfs` as the fallback remote with the schemes GIO
reports (`lcmd_gio::supported_uri_schemes()`, which includes `file`), so
mounted GVfs servers need no per-location registrations. The list is read when
the window is created: a scheme GIO only gains later (GVfs started after the
window) resolves to `UnsupportedVfs` until the next window.
A `gio::File` for a URI is made only by `lcmd_gio::file_for_uri` (a clippy lint
forbids `gio::File::for_uri`): GVfs is not safe when threads create and drop files
of one server, see `lcmd-gio/src/remote_file.rs`.

There is no separate provider trait: a `Vfs` receives the full `Location` in
every call, so one instance serves a whole scheme or namespace.

**Cloud stores** (S3 and compatible, Azure Blob) are `lcmd-cloud::CloudVfs`,
one instance per process registered for `s3`, `azure` and `az` in every
window's registry (`lcmd-app/src/network/cloud.rs`). `lcmd-cloud` depends on
`lcmd-core` and `object_store` (features `aws-base`, `azure-base`, `reqwest`,
`ring`; rustls on ring, installed as the process's default crypto provider
before the first client is built) but not on
GLib or GTK. Locations are `Location::Remote` URIs (`s3://bucket/prefix`,
`azure://account/container/prefix`, parsed by `lcmd_core::network::CloudUri`);
the `FsInfo` has kind `s3`/`azure`, `PathStyle::ObjectKey`,
`DirectoryModel::Emulated` (a folder is a key prefix; New folder writes an
empty `prefix/` marker), no permission model, and the capabilities `READ`,
`WRITE`, `RENAME`, `CREATE_DIR`, `REMOVE`, `SEEK`, `SERVER_SIDE_COPY` and
`ATOMIC_REPLACE` (a write appears only when committed, so copies write in place
instead of through a temporary name). The copy engine uses `Vfs::copy_file`
for copies within one bucket (server-side) and, for `Emulated` folders, the
Rename job copies and deletes entry by entry with progress. `CloudVfs` owns a
small Tokio runtime (two workers); every `Vfs` call blocks on it with
`block_on`-style waiting that polls the `CancelToken` and aborts the request,
so it is only called from worker threads (listings, jobs, `gio::spawn_blocking`
for connection checks), never on the GTK main thread. Reads are ranged GETs
that grow while sequential; writes buffer one 8 MiB part and switch to a
multipart upload beyond it. Each bucket or container gets its own client: one
configured from a saved location (`CloudConfig::from_location`: endpoint,
region, path style, keys or environment, timeouts), else an anonymous one.
Secrets come from the credential store (keyring or encrypted settings) or a
dialog and go straight to `CloudVfs::configure`; they never enter URIs,
configuration, the session or messages (errors are redacted). Object stores
send no change notifications: the remote watcher skips them and panels showing
one are refreshed after each finished job. `CloudVfs::insert_store` is the test
seam (`object_store::memory::InMemory`), `CloudVfs::insert_memory_account` the
one of the account level.

What `object_store` cannot do goes through a small REST client in
`lcmd-cloud/src/rest/`: buckets and containers themselves, and folder markers
(an `object_store` path cannot end with `/`: on Azure it turned `prefix/` into
a zero-byte blob `prefix`, a file). It is generic for further services: a
`Request` (method, endpoint, decoded path segments, query, headers, body) is
signed by a `Signer` (AWS Signature Version 4, Azure Shared Key, a SAS, the
environment's provider chain of `object_store`, or nothing) and sent by a
`Transport` (one reqwest client with the location's timeouts, retries of
transient failures of idempotent requests, no redirects, response bodies up to
8 MiB); `S3Service` and `AzureService` build their requests on it and read
answers with the strict, bounded XML reader of `rest/xml.rs` (no document
types, no entities but the predefined ones, depth, size and count limits).
`CloudConfig::service` builds the service from the same settings as the
`object_store` client. The account level is `s3:///` or `azure://account/`
(`CloudUri` with an empty container): `CloudVfs::configure` with such a URI
keeps the account's configuration, from which the clients of its buckets or
containers are made, and records the account in
`lcmd_core::network::set_cloud_account_browsable`, so that `parent_location`
of a bucket root leads to the account level (for accounts opened there only).
Its `FsInfo` (label "S3 account" or "Azure storage account") allows `READ`,
`CREATE_DIR` and `REMOVE` only: Mkdir of `s3://name/` creates the bucket after
`check_new_container_name`, the Delete job's `remove_tree` of a bucket root
empties an S3 bucket and deletes it (Azure deletes a container with its
contents), and copying in or renaming is denied by the policy.

**Azure Data Lake Storage and Azure Files** (`adls://account/filesystem/path`,
`azfiles://account/share/path`; `CloudProvider::AzureDfs`/`AzureFiles`) are
served by the same `CloudVfs`, but without `object_store`: `lcmd-cloud/src/hier.rs`
dispatches (`hier_uri`) to one `rest::HierService` per account, an enum over
`DfsService` (`rest/dfs.rs`: JSON answers, parsed with `serde_json` from the
bounded body; create, append and flush, ranged GET, delete with `recursive`,
rename by `x-ms-rename-source`) and `FilesService` (`rest/files.rs`: XML
answers through `xml::records`; Create File and Put Range of at most 4 MiB,
with the file grown by Set File Properties before each range because the final
size is unknown, Rename File/Directory, recursive delete by walking). Their
`FsInfo` is `DirectoryModel::Real` with `READ`, `WRITE`, `RENAME`,
`CREATE_DIR`, `REMOVE` and `SEEK` but neither `ATOMIC_REPLACE` nor
`SERVER_SIDE_COPY`: copies write a temporary sibling and rename it (atomic),
move is a real rename. A writer sends one chunk (`Tuning::part_size`) at a
time and deletes the partial file when dropped before its flush. Both use
the Shared Key string to sign of Blob (same format for the File service, per
the Shared Key documentation) and the existing SAS and environment signers.
The account's service is configured from the saved location and there is no
anonymous mode. Tests: `rest/fake.rs` is a stateful fake of both services that
also verifies every request's signature (`hier_tests.rs` drives the backend
through it); Azurite has neither service. Both
were checked against real Azure accounts.

**Built-in SFTP** is `lcmd-sftp::SftpVfs` (`russh` on ring and RustCrypto,
`russh-sftp`; no OpenSSL, libssh2 or system `ssh`), registered for `sftp` where
GVfs does not serve it (Windows, or Linux without the backend) and else only
with `network.sftp_builtin` (GVfs is the default there). It owns a
small Tokio runtime and blocks the calling worker thread, like `CloudVfs`. One
connection per user, host and port serves every panel and job; a lost one is
made again without questions and the operation tried once more; a folder
listing is not, and ends with the error, as part of it may have been given (each
`READDIR` answer is passed on as it arrives). The rules
both SFTP paths follow (`lcmd-core/src/network/ssh.rs`, `known_hosts.rs`):

- *The agent first.* lcmd never asks for a passphrase the agent can answer,
  and offers to remember one only when no agent runs. A key file chosen for a
  location does not stop the agent from being used, except with
  `IdentitiesOnly`.
- *Host keys are the user's decision.* An unknown key is shown with refusing
  as the default and goes into OpenSSH's own `known_hosts`; a changed or
  revoked one is refused and never offered.
- *Settings hold paths, never key material.* GVfs takes no key option in a
  URI, so a location's key file becomes a `Host lcmd-<id>` block in
  `~/.ssh/config.d/lcmd`; panels, history and bookmarks keep the real host.
- *Tests* use a throwaway `sshd` with its own keys and agent, never a real
  server.

**Built-in FTP** is `lcmd-ftp::FtpVfs`, for `ftp`, `ftps` and `ftpis`, meant for
Windows, for Linux where GVfs does not serve the scheme and, with
`network.ftp_builtin`, for the rest of Linux (GVfs stays the default there).
The choice is made for each scheme. It is a client of its own on `rustls` with the platform's
certificate verification, and adds no crate to lcmd: the reasons against a
library are in the crate documentation, which also describes the rest. In short:

- *The schemes are those of GVfs*, so saved locations keep their meaning:
  `ftps` is explicit TLS on port 21, `ftpis` implicit TLS on port 990.
  Encryption an address asks for is never given up; an unencrypted login says
  whether the server offers more (`Connected::tls_offered`,
  `Prompt::Password::encrypted`).
- *A certificate the platform does not trust is the user's decision*, by its
  SHA-256 fingerprint, which the caller stores per host and port. Nothing
  secret is sent before, and data connections must show the same certificate.
- *TLS 1.2 before 1.3.* Servers insist that a data connection resumes the TLS
  session of its control connection. Tickets of TLS 1.3 work once each and run
  out, so 1.3 is used only with servers that have nothing else, and a connection
  without tickets is replaced.
- *A pool per server* (`pool.rs`), as FTP carries one transfer per connection:
  three connections by default, fewer when the server refuses more. An open file
  that is not being read gives its connection to whoever waits. With none open,
  one operation makes the first and its error is the answer for all that waited,
  so that they neither refuse each other nor try a wrong password one by one. A
  server with room for few may still count a closed connection: it is tried
  again a few times, with growing pauses, for all of them together.
- *Nothing is lost silently*: a line of a listing that is not understood fails
  the listing; a transfer counts only with the server's final reply and the
  right size; a command never contains a line break.
- *Listings are given as they arrive* (`lcmd_core::vfs::listing`), from a
  thread that does not wait for the sink, so that a sink may use the same server.
  Links are looked at after the transfer, which keeps the control connection
  busy. A listing that lost its connection is read once more, and what was
  given before is not given again. With `LIST -a`, nothing is given until `.`
  or `..` shows that `-a` was understood.
- *Times* are to the second with `MLSD`; those of `LIST` have no time zone, so
  `FsTraits::mtime_resolution` is a day there.
- *Tests*: a scripted server in Rust that misbehaves on request, and vsftpd and
  ProFTPD as the test user inside the test containers (Arch has no ProFTPD: it
  runs with `--minimum`).

**The app's side** of both built-in clients is in `lcmd-app/src/network/`:
`sftp.rs` and `ftp.rs` hold one backend per process, route the schemes of every
registry and follow their setting; `builtin.rs` hands the questions of a
connecting client (a worker thread) to dialogs on the main loop. For FTP the
login of a saved location is also the source of a connection the app did not
make itself (a restored tab, without a password), a certificate trusted for
good is a field of the location (`trusted_certificate`), and editing or
removing a location's password, user, certificate or address closes its
connections first (`FtpVfs::forget`).

**An app feature's virtual FS** (search results, branch view, disk usage) registers its
`Vfs` for a `Location::Virtual { id }` and navigates there. Today's features
use exact registrations with unique ids (`search-N`, `branch-N`); a feature
that serves many ids from one backend registers a namespace prefix instead
(by convention `name:`; disk usage registers `usage:` once for all its views). Remove the registration with `unregister` (or
`unregister_virtual_namespace`) when no tab or history entry can reach the
location any more; until then it stays so that Back still works. A virtual
id without a backend (for example from a restored session) resolves to
`UnsupportedVfs` ("This virtual folder is no longer available").

**Session persistence.** `Vfs::restorable(location)` (default: true except for
`Location::Virtual`) says whether a new process can open the location again
from the location alone; `VfsRegistry::is_restorable` asks the resolved backend
(an archive also needs a restorable container). A virtual FS whose ids can be
rebuilt from the id (not the case for search results, branch views or disk
usage) overrides it. `SessionFilter` (in `model/session.rs`) applies it when the
session is saved and loaded: a tab on a non-restorable location is saved at its
*origin* (the real folder the view stands for, `results_view::origin` in the
app), else the newest restorable back-history entry, else the home folder;
histories and marks drop such locations.

#### Operation policy

`lcmd-core/src/fileops/policy.rs` decides whether a user operation is allowed, from
the `FsInfo`s of the locations involved and never from the `Location` variant,
and says why not. A backend influences it only through its `FsInfo`.

- **Operations** (`FsOperation`): `Copy`, `Move`, `Rename`, `Delete`, `Trash`,
  `CreateDir`, `CreateFile`, `Edit` (external editor), `View`, `Open` (default
  or chosen application), `SetAttributes(AttributeChange)` (permissions,
  ownership, times, Windows attributes), `CreateSymlink`, `CreateHardlink`,
  `Pack`, `Unpack`, `UpdateArchive` (add to / delete from an archive file),
  `Restore` and `EmptyTrash` (only in the trash, see `lcmd-core/src/fileops/trash.rs`),
  `TestArchive`, `OpenTerminal` (also the command line), `Browse` (list,
  enter an archive, folder sizes, branch view), `Search`, `Compare` (and
  sync). Commands that do not depend on a file system (navigation, tabs, view
  settings) are not operations and stay available. Clipboard copy/cut and
  paste, and drops, are `Copy`/`Move` once the target is known (without a
  target only the sources are checked).
- **Context** (`OpContext`): `sources` are the infos of what the operation
  reads or changes in place (the selected entries or the panel's folder),
  `target` the folder it creates entries in; `OpContext::at(info)` is both for
  an operation in one folder. `same_file_system` allows `MOVE` instead of
  copy + delete and hard links; `directories` adds `CREATE_DIR` on the target.
- **Many sources**: `VfsRegistry::check` asks for the `FsInfo` of a folder once
  instead of for each of its entries where the backend says that it describes
  them (`Vfs::described_by_folder`; locally: not a link, junction or mount
  point). On Windows every question asks the volume on a thread of its own.
- **Rules** (`check(op, &context)`, pure): per side, in this order: a location
  no backend handles (`kind` `unsupported`) is refused with its label; a side
  that is modified must not be `read_only`; `Edit`, `Pack`, `Unpack`,
  `UpdateArchive`, `TestArchive` and `OpenTerminal` need `LOCAL_PATH`
  (`Open` also accepts `PathStyle::Uri`, `Search` an archive); then the
  capabilities: `Copy` READ → WRITE, `Move` READ + REMOVE → WRITE (or MOVE on
  both within one file system), `Rename` RENAME, `Delete` REMOVE, `Trash`
  TRASH, `Restore` TRASH_BIN, `EmptyTrash` TRASH_BIN + REMOVE, `CreateDir` CREATE_DIR, `CreateFile` WRITE, `CreateSymlink` SYMLINK,
  `CreateHardlink` HARDLINK on the same file system, `SetAttributes` the
  matching flag, `Unpack` WRITE + CREATE_DIR on the target.
- **Denials** (`Denial { code: DenialCode, reason }`, also
  `VfsError::Denied`): the code (`Unsupported`, `ReadOnly(reason)`,
  `MissingCapability(caps)`, `NotLocal`, `CrossFileSystem`,
  `InvalidName(problem)`, `TooLarge`) for logic and tests, and a sentence for
  people built from the label: "ZIP archives are read-only", "This folder is on
  a read-only mount (ext4)", "SFTP locations have no trash", "FAT file systems
  do not support symbolic links", "The terminal works only in local folders,
  not in ZIP archives", "“foo:” locations are not supported". Labels are put in
  the plural ("Windows share (SMB)" → "Windows shares (SMB)"; acronyms get
  "locations"; "Local file system (vfat)" → "FAT file systems"), so a backend
  only has to choose a sentence-case singular label.
- **Per-entry prechecks**: `check_name(name, info)` (the `NameRules`:
  "“a:b” is not a valid name on Windows shares (SMB): “:” is not allowed"),
  `check_file_size(size, info)` (`max_file_size`: "FAT file systems cannot store
  files larger than 4 GiB"), `check_file(name, size, info)` (both, naming the
  file) and `same_name(a, b, info)` (the `CaseSensitivity`, for conflict
  detection from listings).
- **Registry helper**: `VfsRegistry::check(op, sources, target)` resolves the
  infos (for `Move`/`Rename`/`Delete`/`Trash` that of each source's parent
  folder when the same backend serves it, once per distinct location) and sets
  `same_file_system` (same backend, kind and label). It calls `info()`, which
  may block for GVfs: use it from workers.

**Jobs** check in `plan`, before touching anything, and fail with
`Outcome::Failed(reason)`: `Copy`, `Move`, `Delete` (permanent or trash),
`Mkdir` (per parent), `Rename` (also the new name), `Pack`, `Unpack`,
`AddToArchive`/`DeleteFromZip` (`UpdateArchive` on the archive file's folder),
`TestArchive`. While copying, every entry's destination name, a file's size
and a link's kind are checked against the target's info before anything is
written (`fileops/ops/transfer.rs`, `CopyDest`): a refused top-level item goes to the job's
usual error question; inside a folder each refused entry gets its own
question (skip, retry, abort), skipped entries become job errors, and a moved
folder with skipped entries is kept. A move that only changes the case of a
name on a case-insensitive file system renames in place instead of reporting
a conflict with itself. `sync::check_actions` checks the directions a
synchronisation uses before its jobs are submitted. Checks that stay on
`Location` variants are structural (building child paths and URIs, local fast
paths such as `rename(2)` and kernel copies) or security (archive members are
extracted through the no-follow path and keep single-component names); they are
commented as such.

**The UI** must not call `info()` on the GTK thread. The listing worker sends
`Msg::ListingInfo` with the folder's `FsInfo` after the entries (so a slow GVfs
query never delays a listing); the reducer stores it in `TabState::fs_info`
(cleared when the tab navigates elsewhere, kept across refreshes) and emits
`StateChange::FsInfoChanged`. Commands use `policy::check` with the active and
the other panel's infos to set their sensitivity and show the denial's reason;
the jobs check again with fresh infos.

#### Permissions and attributes

`lcmd-core/src/fileops/perms/` models what the properties editor shows and changes;
the editor is `lcmd-app/src/properties/` (see "Properties editor" in docs/UI.md).

- **Model.** `PermissionSet::of(entry, model)` reads one entry in the file
  system's `PermissionModel` (`FsTraits::permissions`): Unix mode bits (with
  setuid, setgid, sticky) + uid + gid, or Windows `FILE_ATTRIBUTE_*` bits.
  `PermissionSummary::of(entries, model)` combines a selection: `BitSummary`
  (`on` / `mixed` masks, read as `Tri::{On, Off, Mixed}`) for the mode and the
  attributes, `Common<T>` (`Same`, `Mixed`, `Unknown`) for owner, group and
  times. Links do not count for the mode. The editor changes a copy and
  `original.change_to(&edited)` returns the minimal `PermissionChange` (bits
  set or cleared only where they differ, so recursion keeps what the user did
  not touch). `perms::mode` converts octal (`0755`) and symbolic (`rwxr-x---`,
  `s`/`S`/`t`/`T`) forms.
- **What may change.** `perms::editable(info)` asks the policy
  (`FsOperation::SetAttributes(AttributeChange::…)`) for permissions,
  ownership, times and Windows attributes, plus the model (Unix bits and owners
  only with `PermissionModel::Posix`, attributes only with
  `WindowsAttributes`) and `LOCAL_PATH` (changes go to native paths) or
  `CHANGE_ATTRIBUTES` (the backend changes them itself, see below). Archives
  and virtual folders are refused as read-only, FAT as "do not support
  permissions". Privileges are separate, in `perms::accounts`:
  `can_change_owner()` (root or `CAP_CHOWN` in `CapEff`, else
  `DenialCode::NotPermitted`), `can_change_group(owner)` and
  `assignable_groups()` (all groups when privileged, else the process's own
  groups with a `limited` note). Names come from NSS through `nix`
  (`getpwuid_r` and friends); `users()` / `groups()` enumerate with `getent`
  and fall back to `/etc/passwd` / `/etc/group`. On Windows these are stubs.
- **The job.** `ChangeAttributes { targets, files, folders, recursion }`
  (`JobKind::ChangeAttributes`) gives folders and everything else separate
  changes (`exec_only_for_folders()` is `chmod`'s `X`); `Recursion` is
  `None`, `All`, `FilesOnly` or `FoldersOnly` for the contents of selected
  folders. The plan checks `editable` for every kind of change requested,
  rejects uid/gid `u32::MAX`, and counts entries for progress. The run never
  follows symbolic links: on Linux (`apply/linux.rs`) every entry is reached
  through directory descriptors (`openat` with `O_NOFOLLOW`, `fchownat` and
  `utimensat` with `AT_SYMLINK_NOFOLLOW`, the mode through an `O_PATH`
  descriptor and `/proc/self/fd`, as Linux has no `lchmod`); links get owner and
  times but never a mode. Elsewhere `apply/portable.rs` does the same walk
  with paths (`lchown`, `filetime`, `SetFileAttributesW`); the unit tests run
  both on Linux. Owner and group change before the mode (chown clears setuid);
  a folder whose new mode takes away read or search permission is changed after
  its contents. Errors are collected per entry with a sentence-style message
  and the job continues (`Outcome::Partial`).
- **Through a backend.** Targets on a backend with `CHANGE_ATTRIBUTES` (the
  built-in SFTP client) are walked by `perms/remote.rs` through the `Vfs`:
  `stat` (a link describes itself) right before every change and listing,
  changes only with `Vfs::set_entry_attributes`, which never follows a link
  (SFTP: `lsetstat@openssh.com`, else `lstat` and `setstat`, never on a
  link), the mode read back afterwards since a server may drop bits without an
  error, and the walk ends at the first sign that the server is gone. Only
  permissions and modification times; unlike the native walk there are no
  directory handles, so a folder swapped for a link by someone else between
  the look and the listing is not noticed.
- **File-system properties.** `perms::fs_properties::fs_properties(registry,
  platform, location)` (blocking) returns labelled `PropertyGroup`s ("File
  system", "Space", "Names", "Features") from the `FsInfo`, the mount
  (`LocalVfs::mount_of`: mount point, type, source, device number on Linux)
  and the free space; `describe(info, details)` is the pure part.
- **Not supported:** ACLs and extended attributes, Windows owners, changing
  compressed or encrypted attributes, and changes on non-local backends.

#### Disk usage

`lcmd-core/src/tools/disk_usage/` is the GLib-free core of the disk usage tool (the
interface is separate). Entry points:

- `scan(vfs, &UsageOptions, &CancelToken, progress)` / `start_scan(...)` (a
  worker thread with an event channel) walk a folder through the `Vfs` the
  registry resolves, so archives and remote places work too, and build a
  `UsageTree`. Progress events are throttled to one per 100 ms. Unreadable
  folders are counted (`UsageTree::errors`, `unreadable()`), never fatal; only
  the root failing or cancellation fail the scan.
- Options: `LinkPolicy` (`DontFollow` counts a link as itself; `Follow`
  resolves links of local locations, remembering folders by
  `(unix.dev, unix.inode)` so loops and bind mounts are entered once),
  `MountPolicy` (`StayOnFileSystem` keeps other devices as empty
  `is_mount_point` nodes, `Cross`, `Skip`), `SizeMeasure` (`Apparent` or
  `Allocated` from `unix.allocated`, per-file fallback to the apparent size).
  Hard links (`unix.nlink > 1`) count once per `(dev, inode)`; further names
  are `is_duplicate` nodes of size 0. Both measures are stored, so the measure,
  the top-N and the mode are *view* options that never need a rescan.
- `UsageTree` stores 48-byte nodes in one vector (children contiguous and sorted
  by name, names interned), about 100 MB per million entries; the scan stops at
  `UsageOptions::entry_limit` (default 4 million) and sets `truncated`.
  `top_page(node, view, page)` returns one page of the biggest items of a
  folder: direct children (`UsageMode::Children`) or the biggest files and
  folders anywhere below (`AnyLevel`), `view.top` per page, plus an `Others`
  aggregate for what comes after the page (none on the last page; a page past
  the end is the last one). Shares are per-mille of the whole folder's total on
  every page; in the children mode they are rounded by largest remainder, so
  all items of all pages add up to exactly 1000.
- `UsageCache` keeps trees by `ScanKey` (root, links, mounts; at most 8, least
  recently used evicted) and hands out *sessions* (a tree plus a view).
  `open(&options)` serves a folder below a cached root without scanning;
  `invalidate`, `apply_removed` and `apply_moved` keep totals right after file
  operations (a move from outside the tree is unknown: invalidate instead).
- `UsageVfs` is the read-only listing (`FsKind` `app/usage`, label "Disk
  usage"). Register it with `register_virtual_namespace("usage:", ...)`. A
  location is `usage:<session>[/<relative path>]`, where each
  `OTHERS_SEGMENT` ("\0others") after a folder means one page further for that
  folder (`[a, OTHERS, OTHERS]` is page 2 of `a`; a folder drilled into from a
  page keeps the page segments of its parent, so going up returns to the page;
  changing the count or the mode keeps the page number, clamped to the last
  page) (`usage_location`, `parse_usage_location`, `parent_usage_location`;
  `UsageCache::usage_location_of(current, real_dir)` for drilling down and
  `real_location(usage)` for "show in the other panel"). `read_dir` yields the
  real entries (stat'ed through the back end that owns them, so operations act
  on the real files) with extras `app.usage.size` (Size), `app.usage.share`
  (UInt, per-mille), `app.usage.files`, `app.usage.path` (relative path, to tell
  equal names apart in the any-level mode) and, for the Others row (a virtual
  folder listing the next page, then another Others row),
  `app.usage.others` and `app.usage.count`. The entry's own `size` field is not
  replaced; the interface shows `app.usage.size`.

### File operations

Before scanning, jobs reserve their local source paths and destination parent
directories across managers in the process. Overlapping reservations wait until
the earlier job finishes, so conflict checks see completed writes. A job is
`Preparing` while it resolves these paths and `Queued` only while it waits for a
slot or for another job's reservation. Unknown or
non-local locations conservatively reserve the entire engine; independent local
paths can run in parallel. Queued jobs remain cancellable. This coordination
does not lock out external processes or other application instances.

Removing a local folder for good goes through one descriptor-based walk
(`vfs/local/read_only.rs`, Linux): `openat`/`statat`/`unlinkat` with
`O_NOFOLLOW` and device/inode re-checks, never following links or entering
anything that is mounted. A search for mounts, by the mount number of `statx`
(bind mounts count, btrfs subvolumes do not), comes before the first removal and
refuses the whole item (`VfsError::Mounted`); a mount that appears later stops the
walk. The trash purge uses it with the user's own read-only
folders made writable (`u+rwx`, never another user's folder); a permanent
delete job first looks for such folders (`Vfs::remove_tree` with
`ReadOnlyFolders::Ask`, nothing removed yet) and asks
`JobQuestion::ReadOnlyFolders` once ("Delete read-only folders?": Delete, Skip,
Abort, with the job's "Apply to all", `JobCtx::resolve_read_only`). Moving a
read-only folder of the user to the trash or restoring it from there adds
`u+w` for the rename (Linux needs it to change the folder's `..`) and restores
the mode afterwards (`make_movable`).

**Moving to the trash** on Linux is lcmd's own (`fileops/trash/put.rs`, after the
freedesktop.org trash specification 1.0): the record is created first
(`O_EXCL` reserves the name), then one rename that replaces nothing, and on any
failure the record is removed. It never copies. The home trash takes what is on
its mount; other items go to `$topdir/.Trash/$uid` (only under a `.Trash` with
the sticky bit that is no link) or `$topdir/.Trash-$uid`, made with mode 0700,
never through a link and only used when it is the user's. The `trash` crate
moves to the Recycle Bin on Windows, and on both systems lists and restores; the
crate's move on Linux is not used, as it copies and then removes the source
where the disk has no usable trash folder. Of the trash directories the crate
finds, lcmd uses the home trash and those that are the user's and no link, as
are their `files` and `info` (`fileops/trash/record.rs`): the crate follows such
a link. A name that is no valid UTF-8 gets a text name in `files/` (the record
keeps the real one), as an item is named by the path of its record.

On Windows the list comes from the records (`$Recycle.Bin\<SID>\$I…`, without
the SID folder on FAT and exFAT) of each drive
(`fileops/trash/recycle_bin.rs`), not from the shell, which asks about one item
after another (most of a minute for 20 000). The bin folder is listed once,
which gives size and kind of each `$R…`, the records are read by a few threads,
and the items are handed over in batches. Records are untrusted: read up to a
limit and checked. The shell is asked, after that and only for the items still
missing, when one, or the bin of a drive, cannot be read, when a user folder is
redirected to a server without a drive letter, or when some volume has items
that the drives did not give (one mounted into a folder only; the volumes are
those the registry knows).

Some items cannot go to the trash (`platform/cannot_recycle.rs` tells these
failures from others): on Linux a disk without a usable trash folder, a mount
with `x-gvfs-notrash`, a rename across file systems (a btrfs subvolume) or a
folder with something mounted inside; on Windows what the Recycle Bin refuses.
`ops/not_recycled.rs` tries the items of a refused call one by one, lets the
other calls go on, and then asks `JobQuestion::NotRecyclable` once for each
reason (Delete permanently, Skip, Abort). Any other failure ends the job as an
error.

**Archive jobs** follow the same rule: what is written has a partial name
(`partial_file`, `.lcmd-part-…`) until it is complete; a changed ZIP or TAR
archive replaces the old one only if that one is as it was when the job read it
(`commit_temp`); a TAR member gets exactly the bytes its header announces.
`ops/archive/fault_tests.rs` makes the steps fail and kills the process there.

**No file lost, whatever fails.** A local file is written under a partial
`.lcmd-part` name and renamed over its name in one step (split, join, encode,
decode and checksum files too, `split::Staged`; a link that replaces something
likewise). A move that copies (`ops/durable.rs`) removes a source only after
`syncfs` of the destination (Linux; one call for up to 1000 sources, 256 MiB or
5 seconds of copying, so many small files are not slowed down one by one) and
after comparing it with what was copied: a source that changed or got new
entries meanwhile is kept, and one whose local copy is no longer there with its
size. In administrator mode the helper does the `syncfs` (`Request::MakeDurable`),
as only that may open every folder, and the sources are compared through it.
Windows syncs a volume for administrators only: there each copied file is flushed,
several at a time (`flush_files`), and one that fails keeps its own source. A
drive that knows no flush counts as written (`replacing::unless_unknown`).
Windows cannot flush folders, so the names of new files are left to the system.
The steps can be made to fail, or the process killed there, in tests (`fileops/fault.rs`, `ops/fault_tests.rs`).

**Nothing replaced unasked, nothing in the wrong folder.** A name that was free
when a job looked is given with a rename that never replaces
(`in_place::rename_new`: `RENAME_NOREPLACE`, `MoveFileEx` without its flag; a
look right before where there is none). When it is taken by then, `ops/late.rs`
treats the item as an ordinary conflict and names the finished copy after the
answer. Copy and move know their local target folders by device and inode
(`ops/target_folders.rs`) and look at them before they create or rename
something there. File systems that make inode numbers up (FAT, exFAT, network,
FUSE) and Windows are judged by device and resolved path. Servers are not asked
again: there an item may still replace what appeared. Unpacking, 7z volumes,
splitting, joining and multi-rename use the same rename but ask nothing: the item
fails (`ops/late_name_tests.rs`).

**What a run leaves when it is killed** (`fileops/unfinished.rs`). A guard
(`Unfinished`) stands for every temporary file and folder a job makes; a thread
writes down, twice a second, those that are still there, in
`unfinished/RUN.notes` of the state folder. Small files come and go in between,
so 100,000 of them cost no write at all; nothing is synced, as the notes are for
the end of the process and not of the system. The file is locked while the run
lasts, as the marker of `diagnostics/run.rs` is, so several lcmd do not touch
each other's. `sweep` reads the notes of runs that are over, on a thread at the
start and again when a disk is mounted (`operations/unfinished.rs` shows the
result). As it removes without asking, every condition has to hold: the name has
`.lcmd-part-` and the process id of that run; it is a regular file, or a folder
with nothing but such files, and no link; inode and time of birth are the noted
ones, and so is the device or, since device numbers change with a restart or a
replug, the id of the file system; no link leads to its folder, which is walked
and held open with `O_NOFOLLOW` (Linux; elsewhere the path is checked just
before). Whatever does not fit stays and is named. A missing file on a file
system that is not mounted is kept in the notes for 30 days. What may be the only
copy is noted as `aside`, before it is renamed: it is never removed, only given
its name back without replacing anything. Not noted: links, the files of
`save.rs` and of file comments (the text a user typed may be in them only), and what the
administrator helper writes, which removes it itself. So a new temporary file
of a job needs a guard: `part` or `part_folder` if the original is elsewhere,
`aside` if not.

Symbolic links in a copy (`ops/follow.rs`): `CopyOptions::follow_symlinks`
(`file_ops.follow_symlinks`, the dialog's "Copy what symbolic links point to")
copies what a link points to; the copy then goes on from the link's fully
resolved target, and a link to a folder is skipped with an error when that
folder is, or holds, one of the folders being copied (`CopyDest::open_folders`
against `fs::canonicalize`, so a loop ends after one round). A dangling link
is asked about as a read error (skip, retry). Without following, a link is
recreated only between local places on a file system with `VfsCaps::SYMLINK`;
otherwise the job asks `JobQuestion::LinksNotStored` once (Copy target, Skip,
with "Apply to all", `JobCtx::resolve_links`); a skipped link is a job error
and keeps the source of a move. A move that renames within one file system
never gets there.

With a name mask (`CopyOptions::mask`, `ops/filtered.rs`) a followed link to a
folder is a folder to the walk: the mask applies to what is inside, not to the
link's name, and a loop is found against the folders the walk is listing. The
files behind a link are copied from the resolved target and never renamed or
removed. A move removes the link itself only when everything behind it arrived:
a file the mask does not take, a folder without files, a loop, a skipped or
failed file keeps it (links behind a link are never removed). A move reads
through links first and removes moved links last, so that moving the real files
or another link cannot break one that is still to be read. Not covered: with
following off, a link to a folder that matches the mask by its name and is
copied as its target (the answer to `LinksNotStored`) is copied whole, without
the mask.

Room at the destination (`ops/space.rs`): when a copy, or a move between file
systems, starts (not when its dialog closes: jobs queued before it change the
free space), the job compares the bytes to write with `Platform::free_space`
and looks for files a FAT volume cannot hold (4 GiB). Both are questions
(`JobCtx::ask_not_enough_space`, `ask_files_too_large`), not refusals
as for Unpack, because the sum is approximate: files that will be
overwritten, block sizes, compression. An unknown free space asks nothing.

Resuming a copy (`ops/conflict.rs`, `resume_file`): offered only for a target
file smaller than its source where the destination can append
(`Vfs::open_append`). The last bytes of the target are compared with the same
range of the source first, and a difference is `NotPartial`: nothing is
written and the question offers Overwrite. A cancel keeps the partial file for
the next resume.

Local-to-local file data is copied by the kernel when `file_ops.native_copy`
(default on, read each time an operation is created, so no restart) is set.
`ops/native_copy.rs` tries a reflink clone (`FICLONE`), then chunked 32 MiB
`copy_file_range(2)` (which skips holes with `SEEK_DATA`/`SEEK_HOLE` and
extends the temporary file with `set_len`, so sparse files stay sparse), and
otherwise reports "not handled" so the userspace loop runs. Progress, pause and
cancellation are checked between chunks; a clone reports the whole file at once;
a mid-copy fallback rolls the progress back first. Only regular, non-empty
local sources use it; remote, archive and special sources are unchanged. The
`.lcmd-part` temporary file, metadata preservation and atomic rename are shared
with the userspace path. "Verify after copy" still runs but must re-read the
source (the kernel copy never passes the bytes through the app), so it reads
both files. `CopyOptions::method_counts` tallies the methods used and
`LCMD_DEBUG_COPY=1` prints one line per file. Move always tries `rename(2)`
first (a directory is one rename) and only on failure (such as `EXDEV`) copies
and deletes. Pack, unpack and archive copies compress or extract streams and do
not use the helper.

### System menu (Windows)

The context menu of the Windows shell runs libraries of other programs in the
process that shows it, and only `unsafe` calls reach it. So a program of its own
shows it, `lcmd-shellmenu.exe` (crate `lcmd-shellmenu`), one process for each
menu; `lcmd.exe` gets no new `unsafe` code and does not notice more of a crash
than a message. The library of the crate has what can be tested without Windows,
the program only the calls (`src/shell.rs`, the one module where `unsafe` is
allowed).

- **Start.** lcmd starts the helper from the folder of `lcmd.exe` only, never
  through `PATH`, and works with it on threads of its own (`client`).
- **Request** (standard input, `protocol`): items of one folder or the empty space
  of one, the point (physical pixels in lcmd's window, which the helper turns into
  screen coordinates) and the paths as 16-bit units, bounded in number and length.
  Both sides check them. A path is never resolved: a link stays the link. The shell
  drops dots and spaces at the end of a name, so such names are refused, and the
  helper compares the name of every item the shell found with the one it asked for.
- **Answers** (standard output): shown, closed, chosen, done, failed. The output is
  not trusted, as other libraries can print there: lines without the helper's
  prefix, too long ones and answers out of turn are ignored.
- **Time limit.** A menu has 15 seconds to appear, a minute on network paths, and
  more for many files. Then, or when another menu is asked for first, the helper is
  ended. Once it has shown a menu lcmd never ends it: a copy, a dialog or the
  clipboard may depend on it.
- **End.** A command returns before its work begins, and the shell gives no
  reliable sign of its end. The helper stays until it has had no visible window and
  no noteworthy reading or writing for five seconds (`rules::Quiet`), also after
  lcmd's end.
- **Focus.** The menu belongs to an invisible window of the helper; a window of
  lcmd as its owner would tie the input of both processes together. A menu that
  does not get the foreground, or loses it, is closed (`rules::ForegroundWatch`).
  After a command the helper hands the foreground back to lcmd: at once if the
  command filled the clipboard, else after two seconds without a dialog
  (`rules::Keyboard`); a dialog that comes later would open behind lcmd. Before it
  opens the menu it clears the mouse buttons from the key state of its thread, which
  starts while the right button is down and never hears that it came up: a menu
  ignores the keyboard as long as it takes a button for pressed.

### Syntax highlighting (viewer and Quick View)

`lcmd-core/src/tools/viewer/syntax/` (no GTK) colours text by token. The
design, so that later parts only add data and families:

- **Own small lexers** instead of `syntect` or `tree-sitter`: those bring a
  grammar or regex engine, or C code per language, for colours that need
  tokens only. The price is that nothing meaning-based (types, calls) is
  coloured.
- **A lexer lexes one line.** `Highlighter::lex_line(line, state, &mut spans)`
  appends the `Span`s (byte range, `TokenKind`) of the line and returns the
  `LexState` for the next line. The state is small and `Copy`: a `Carry`
  (block comment with a nesting depth, multi-line string with its delimiter,
  continued value, YAML block scalar with its parent indent, here-document
  with its end `Word`, diff hunk with the lines left), plus bracket depth
  and bit stack. Everything that spans lines lives there and nowhere else.
- **Token kinds** are few: keyword, string, number, comment, key, tag (or
  type), punctuation, and added, removed, changed (diffs, log levels). The
  app maps each kind to one Adwaita palette colour (`.syntax-colors
  .syntax-<kind>` in `style.css`, read from probe labels, with `.dark`
  shades), checked by the contrast audit.
- **Families and languages.** The lexers are families (`keyvalue`, `json`,
  `toml`, `yaml`, `diff`, `log`, `script`, `clike`, `markup`, `markdown`,
  `columns`, `prefix`, `bat`, `sieve`); a family that serves several languages
  takes a rules table (`KeyValueRules`: comment bytes, section brackets,
  separators, quotes, continuation, ...). A `Language` (`language.rs`) is a
  row of data: id, translatable name, how to recognise it (file names,
  name prefixes, extensions, `#!` interpreters, content types) and its
  `Family`. `detect` tries the name, then the `#!` line, then the content
  type (the app passes GIO's guess).
- **C-like languages.** `clike` is one lexer for C, C++, Rust, Go, Java, C#,
  JavaScript, TypeScript, Kotlin, Swift, Dart, PHP, CSS, SCSS, SQL and Lua
  (a `ClikeRules` table per language: comment markers, quote kinds, raw and
  template strings, keywords). What spans lines is kept in the state:
  block comments with a nesting depth (at most 32), strings with their
  delimiter, flags and a count in `indent` (Rust's `#`, Lua's `=`) and a
  `Word` (a C++ raw string's delimiter, at most 16 bytes, or a SQL
  dollar-quote tag), a PHP here document's end word, and for JavaScript
  template strings a stack of the open braces in `braces` (15 entries, one
  bit each, 1 for a `${`), so a `}` that closes an interpolation returns to
  the string. A `/` is a regular expression or a division by the token
  before it (one bit in the state; see the module comment of `clike.rs`).
  Searches ahead on a line (a regular expression, a character literal, a CSS
  declaration) are bounded. Only tokens are coloured: keywords, strings,
  numbers, comments, preprocessor lines, attributes, annotations, Rust
  macros and lifetimes, PHP and SCSS variables, CSS properties.
- **Scripts, markup, columns.** `script` is one lexer for the hash-comment
  languages (a `ScriptRules` table: comments, quotes, escapes, variables,
  assignments, keywords). A here document keeps its end `Word` in the state
  (at most 24 bytes: a longer marker is not tracked, and only the first here
  document of a line is) and ends at a line equal to it. `markup` keeps a
  comment, a CDATA section, an unfinished tag and an HTML `<script>`/`<style>`
  text in the carry. That text is lexed by the `clike` JavaScript or CSS rules
  or the `json` lexer, chosen by the element and its `type` attribute
  (`LexState.raw`; templates and unknown types stay plain). `LexState.embed`
  is that lexer's carry and the other fields are its state. The end tag ends
  the text wherever it stands, as in a browser; the browsers' exception for
  `<!--<script>` inside a script is not followed. `markdown` lexes a fenced
  code block with the language named after the fence: `LexState.lang` is that
  language (plus one), `inner` its carry, and the other fields are its state
  while `carry` is `Fence`. `columns` (CSV, `fstab`, `crontab`, `hosts`,
  `passwd`, `group`) colours a column per kind of `ColumnsRules::kinds`
  (cycling for CSV, whose separator comes from the first line and is kept in
  `LexState.sep`); a quoted CSV field over lines is a `Carry::String` whose
  `depth` is the column. Searches ahead on a line (`${...}`, a Markdown link or
  emphasis) look at most 256 or 512 bytes ahead, so a line of unclosed openers
  stays linear.
- **Sieve** (`sieve.rs`, RFC 5228 and Pigeonhole) is a small lexer of its
  own: `clike` and `script` have neither `text:` strings nor tagged
  arguments. A block comment is `Carry::Block` (no nesting), an open quoted
  string `Carry::String`, and the body of a `text:` string `Carry::Heredoc`
  with the end word `.`. `${name}` inside strings is a variable whether or
  not the script requires `variables`. Commands and tests are one table; any
  `:name` is a tagged argument.
- **Guarantees** (property tests in `tests.rs` run every language of the
  table): never panics, never loops or allocates beyond the line's spans
  (at most `MAX_SPANS_PER_LINE`; the state stays exact beyond the cap), spans
  are ordered, non-empty, inside the line on character boundaries, the state
  is valid, and lexing from a saved state equals lexing from the start. A
  family only stops at ASCII bytes (or the line end), which keeps spans on
  character boundaries for any decoded text, U+FFFD included.
- **Pages from the middle of a file.** `ViewerFile::set_syntax(language)`
  starts a thread that follows the indexer and saves the `LexState` at each
  line checkpoint (every 2048 lines). `read_lines` starts from the nearest
  saved state and lexes the lines up to its page (it computes the state
  itself when the thread has not come that far yet); lines are decoded the
  same way in both places (cut at 64 KiB, CR LF handled), so both see the
  same text. A long line is lexed once as a whole and its spans are cut to
  its rows by the app (`spans_in_row`), so rows of one line continue its state.
- **App** (`viewer/viewer_widget/syntax.rs`, `text.rs`): `ViewerLine::spans`
  become one Pango foreground attribute each in the row bind, merged with the
  search match (`without_range` leaves the match uncovered, so it stays on
  top). The rows' spans are kept in step with the `StringList` of rows
  (`rows_append`, `rows_prepend`, `rows_remove_*`). The "Syntax" drop-down
  (key `S`; Auto, Plain text, the languages) reloads the rows. Settings:
  `viewer.highlight_syntax` and `viewer.highlight_limit_mib` (an
  automatically detected syntax is not used above the limit, which the
  drop-down's entry, tooltip and accessible description say; a syntax
  chosen by hand is).

### Formatted view (viewer and Quick View)

`lcmd-core/src/tools/viewer/format/` (no GTK) re-indents JSON, JSONC and XML
for the viewer's Formatted mode (`FormatKind::of_language` maps a syntax
`Language` to a format; HTML, TOML, YAML and INI have none).

- **Text only.** A collapsible tree view of the data was decided against.
- **No tree, no `serde_json`.** The formatters change only the white space
  between tokens, one character at a time, so the key order, the comments and
  all text are kept byte for byte, and a broken or truncated file is formatted
  as far as it goes (stray closers, a missing comma, an unterminated string or
  tag never stop it). The syntax lexer is not used because it works on one
  line and keeps at most 4096 spans per line, which a minified file (one line
  of megabytes) breaks; the formatters use the same token rules.
- **JSON** (`json.rs`): a state machine with a nesting *counter*, not a stack
  (constant memory; a hundred thousand `[` cost nothing). Comments (JSONC) go
  on the line they were on, or on a line of their own when the source had them
  so.
- **XML** (`xml.rs`) uses an own streaming scanner and not `quick-xml`: a
  reader stops at the first error and does not hand back every construct
  byte for byte. Two passes over the same text: the first ([`Analysis`])
  records one bit per element, in document order, for "keep as written" (the
  element has text next to markup or only text, is empty, or says
  `xml:space="preserve"`); the second (`Printer`) writes, keeping such an
  element and everything in it exactly, and putting the children of every
  other on lines of their own. Whitespace between markup is the only thing
  that changes; text, attributes (with their line breaks), comments, CDATA,
  processing instructions and the document type are copied.
- **Limits.** Indentation stops growing at 16 levels (`MAX_INDENT_LEVELS`, 2
  spaces each), so the output is at most `OUTPUT_FACTOR` (40) times the input
  plus `OUTPUT_SLACK` bytes for any input; the property tests check it, that
  only white space changes, that any split of the input into pieces gives the
  same output, and for valid JSON that the value and the key order stay.
  `format_file` formats at most `limit` bytes (the viewer passes the syntax
  highlighting limit, `viewer.highlight_limit_mib`) and writes at most four
  times that, and reports both cuts in `FormatReport`.
- **Viewer.** `ViewerFile::open_formatted` writes the formatted UTF-8 text to
  a temporary file and opens it as a `ViewerFile` of its own (the file goes
  with it), so paging, line numbers, search and syntax colours need no new
  code. The app (`viewer_widget/formatted.rs`) keeps it next to the real
  file: `ViewerMode::Formatted` reads text from `mode_file(inner)` (the
  formatted file in that mode, else the real one) while Hex, Metadata and
  Image keep the real file. The mode is offered when `format_kind` (from the
  syntax in force) is set; `viewer.toggle-formatted` (default `5`) toggles it.

**Adding a language.**

1. A language that an existing family can read is a `static` rules table next
   to its lexer (about 10 to 20 lines, e.g. another `KeyValueRules`) plus a row
   in `LANGUAGES` (`language.rs`): id, `n_!("Name")`, family, file names,
   extensions, interpreters, content types.
2. A new family is a module with `fn lex(rules, line, state, out) -> LexState`
   (use `Sink::push`, the `scan` helpers, and `LexState` for whatever spans
   lines), a variant of `Family` and its arm in `Family::lex`. `clike` (the C-like family, a `ClikeRules` table per language) is such a
   family; the formatter of part 4 reads the same tokens (`Key`, `String`,
   `Punctuation`, comments) of JSON and JSONC.
3. A sample file `samples/NAME.sample` and its `NAME.expected` (the spans as
   `«kind:text»`, written once by reading the failure message of
   `samples_give_the_expected_spans`), unit tests of the tricky constructs in
   `tests.rs`, and run `cargo xtask i18n extract` for the new name.

### Localization (gettext)

- Text domain `lcmd`; catalogs `share/locale/<lang>/LC_MESSAGES/lcmd.mo`
  (relative to the executable: `<exe>/../share/locale`; development builds find
  `target/share/locale`, filled by `cargo xtask i18n compile`;
  `LCMD_LOCALE_DIR` overrides). Sources: `po/<lang>.po`, `po/LINGUAS`,
  generated template `po/lcmd.pot`.
- `lcmd-vfs/src/i18n.rs` holds the lookups (`gettext`, `ngettext`,
  `pgettext`, `npgettext`, `Fill`, markers `n_!`/`nc_!`) as hooks; core stays
  free of gettext. `lcmd-app/src/i18n.rs` registers the real gettext
  (`gettext-rs`, system libintl) before GTK starts, finds the catalogs, lists
  the available languages and applies `interface.language`.
- gettext picks the language from environment variables, and changing the
  environment of a running process is `unsafe`, so `i18n::init` starts the
  program again (Unix: `exec`; Windows: child process) with `LANGUAGE` set,
  once, at the very start. gettext ignores `LANGUAGE` in the plain `C` locale
  (also `C.UTF-8`), so the override needs a real locale.
- Blueprint strings are `_("…")`; GtkBuilder translates them through the
  same domain. Static tables use `n_!` and are translated where displayed.
- `cargo xtask i18n extract` scans the Rust sources itself (GNU xgettext
  has no Rust support before 0.24): tokens via `proc-macro2`, calls of the
  keywords with literal arguments, `// Translators:` comments above the call;
  `xgettext` handles the generated `.ui` files; `xtask/src/i18n_data.rs` reads the
  desktop entry and the metainfo and merges their translations (`merge-data`).

### Scripting (Rhai)

[Rhai](https://rhai.rs/book/) is lcmd's language for user-written expressions
and scripts. `lcmd-core/src/script/` holds the engine and everything built on
it, without GLib; the user reference is [SCRIPTING.md](SCRIPTING.md).

- **Engine.** `ScriptEngine` wraps one `rhai::Engine` in an `Arc` (cheap to
  clone, `Send + Sync`; the crate is built with `sync`, `only_i64`,
  `no_module`, `no_custom_syntax`, `no_time`, never `unchecked`). It starts
  from `Engine::new_raw()` and registers only the core, logic, maths, bit
  field, string, array and map packages. Sandbox: no file, network or process
  access (Rhai has none and none is registered), no modules (`no_module`, so
  no `import` and no resolver to lock down), `eval` disabled, `print`/`debug`
  discarded, strict variables (an unknown name is a compile error) and
  `ScriptLimits` (default 50 000 operations per evaluation, 64 KiB strings,
  10 000-item arrays, 1 000-entry maps, 16 call levels, expression depth
  64/32, 256 variables, 32 functions). Host functions that allocate
  (`pad_left`) check the string limit before allocating.
- **Time.** Core cannot know the local zone, so times go through a
  `TimeFormatter` (`civil(SystemTime) -> CivilTime`); the default `Utc` uses
  `rename::civil_from_days`, and the app injects a `glib::DateTime`-based one
  with `ScriptEngine::with_options`. The strftime subset (`format_civil`) is
  implemented once in core, so every formatter supports the same patterns.
- **Entry API.** Expressions see the entry as read-only variables (`name`,
  `ext`, `size`, `modified`, `created`, `accessed`, `kind`, `is_dir`,
  `is_link`, `hidden`; `ENTRY_VARIABLES`) and any property as
  `entry["key"]` (through `Entry::property`). `PropertyValue` maps to bool,
  `i64` (saturating; also modes and attributes), string or the custom `Time`
  type; a missing property is `()`, which renders as "". Only the variables a
  source mentions are bound per evaluation (a word scan at compile time), and
  `entry` shares an `Arc<Entry>` when the caller has one (`EntryArg`), so a
  render costs one scope and the values it reads. Helpers: `fmt_size*`,
  `octal`, `mode_string`, `attr_string`, `pad_left`/`pad_right`, `text`,
  `basename`, `stem`, `format`, `unix`, `time`, time comparisons and `-`.
- **Expressions and templates.** `Expression` is one compiled script (AST
  compiled once) evaluated per entry: `eval_text`, `eval_bool`,
  `sort_value`. `Template` parses text with `{ expr }` placeholders (`{{`/`}}`
  literal; the brace matcher skips Rhai strings, backtick strings with
  `${}`, raw strings, characters, comments and nested blocks/maps) into
  literal and `Expression` segments; `render` binds the entry once for all
  placeholders. `sort_value` returns an opaque, totally ordered `SortValue`:
  the typed value for a single-placeholder template (numbers exact across
  integer/float, times chronological, strings natural via
  `sort::natural_compare_str`), otherwise the rendered text.
- **Errors.** `ScriptError` (thiserror) distinguishes syntax, template
  (unterminated placeholder, unmatched `}`, empty placeholder), limit
  (`ScriptLimit`) and runtime errors; each carries a `SourcePosition` (line,
  column) in the user's text — placeholder positions are mapped into the whole
  template.

- **Rename.** `lcmd-core/src/tools/rename/` (`mask`, `counter`, `search`,
  `pipeline`, `preset`, `order`) builds on this engine: `[=expr]` masks are
  `Expression`s compiled with extra variables (`counter`, `index`,
  `original`), found with the template scanner (`find_closing`), and the
  post-processing script is one `Expression` with `original`, `name`, `index`,
  `count`. `TimeFormatter` has `date_text`/`time_text` hooks (ISO by default)
  for the locale `[d]`/`[t]` placeholders. See `docs/MULTI_RENAME.md`.
- **Custom columns.** `[[custom_columns]]` (`CustomColumnConfig`) are compiled
  by `CustomColumns::build` (core): an invalid or repeated id is dropped with a
  `CustomColumnProblem`, a template that does not compile stays as a column with
  `error()` and empty cells. The app compiles them with its one `ScriptEngine`
  (local-time `TimeFormatter`, `lcmd-app/src/panel/custom_columns.rs`) at window
  creation and when `custom_columns` is saved, passes the result to the core
  state with `Msg::SetCustomColumns` (kept in `AppState::custom_columns`; the
  reducer sorts with `SortSpec::sort_with`, which computes each entry's
  `SortValue` once per sort for `SortKey::Custom(id)`, and resets a sort by a
  removed column) and rebuilds the custom `ColumnViewColumn`s of every tab
  (`PanelView::refresh_custom_columns`). A view mode lists a column as
  `custom:<id>`.

**Reusing it.** A new feature that takes user expressions (scripted filters,
colour rules, commands) keeps one `ScriptEngine` per window or app, compiles
user text once when the configuration loads (reporting `ScriptError` with its
position), and evaluates per entry with `Expression::eval_bool`/`eval_text`
or `Template::render`, treating an evaluation error as "no value" for that
row. Inputs other than entries get their own binding next to
`api::bind_entry` (a scope with the feature's variables, declared for strict
variables in the compile scope); new host functions go into `api::register`,
must be pure and bounded, and are documented in SCRIPTING.md. Do not enable
modules, `eval` or I/O functions; anything with side effects belongs to the
app layer and needs its own design.

### Plugins

A plugin is a separate program that lcmd starts and talks to over its standard
input and output. [PLUGIN_PROTOCOL.md](PLUGIN_PROTOCOL.md) is the contract. A
program of its own, not a library: it can be written in any language, a crash
ends only the plugin, and lcmd needs no `unsafe` code. There are archive types,
file systems, viewers, commands and fields of files; [PLUGINS.md](PLUGINS.md) is
the guide for authors.

`lcmd-plugin-protocol` has the frames (limits checked before memory is
allocated), the JSON messages, the credit of data streams and the manifest.
`PluginHost` (`lcmd-plugin-host`, in the app as `lcmd_core::plugins` with
`host_options`) lists the plugins of its folders and sends them requests:
`call` for one result, `open` for a `Call` whose events (progress, partial
results, data) the caller reads. The calls block, like all of core; jobs run them
on their worker threads.

A plugin has at most one process, a `Connection` with one mutex for its state and
four threads: *write* sends a queue of frames; *read* sorts what comes in to the
requests and never waits for their readers, because credit bounds what can be
queued; *errors* keeps the last 8 KiB of standard error; *watch* does the
handshake, notices the end of the process, ends it when it is idle, breaks the
protocol or ignores a cancel message, and records the failure (pause, limit)
before the open requests hear of it. Requests of the plugin (a password, a part of
a file) run on a thread each, with the `Callbacks` of the request they belong to.
The caller itself measures the silence while it waits, so a slow reader or a
password dialog costs the plugin no time.
A stream of 200 MB (a 50-megapixel picture as raw RGBA) took about 0.12 s from a
plugin in Rust and 0.03 s from one in Python (release build, desktop; the
Rust one computes each byte), so framing and credit are not what limits a plugin.

On Unix the plugin's standard input and output are socket pairs, which can be shut
down: no thread of lcmd hangs on a program the plugin left behind. Such programs are
ended through `AdoptTree`, which `lcmd-core` implements with the process group or job
object it also uses for user commands; `lcmd-plugin-host` itself has no `unsafe` and
no signal library. If lcmd is killed, plugins see the end of their input; on Windows
the job object ends them as well. The host does not know whether the user trusts a
plugin: whoever calls it must ask first.

**Trust and the app** (`lcmd-core/src/config/plugins.rs`, `lcmd-app/src/plugins/`,
`settings/plugins_page.rs`). A plugin is off until the user turns it on in Preferences >
Plugins, which asks the first time. What was decided:

- `[plugins] trusted` of `machine.toml` holds one entry per id: id, folder, on. The entry
  stays when the plugin is turned off, so the question is shown once; a plugin of the
  same id in another folder is not on and is asked about again, which replaces the entry.
- A new version in the same folder needs no new question. Whoever can write the folder
  can change the program without touching the manifest, so asking about a changed
  version would protect nothing; system plugins are updated by the package manager.
- Only `machine.toml` counts: the section is ignored in the other files and in an old
  single-file configuration. A value of a wrong type turns nothing on and leaves the
  other settings alone.
- The app has one `PluginArchives` (and so one host) for all windows, made when a plugin
  is turned on or the page is opened; until then there is no thread and no process. Each
  registry is attached when its window is built. A change applies to all of them at
  once; tabs inside archives of a plugin that goes off leave them
  (`Msg::LeaveArchive`). At the end of the program the registries get no formats, so
  temporary copies are deleted, and the host is shut down.
- Texts of manifests are shown as plain text; the manifest limits their length.

The tests start real processes: `crates/lcmd-plugin/test_plugin` (Rust, does most
things wrong on request) and `crates/lcmd-plugin/tests/python`.

**Archive types** (`lcmd-formats/src/archive/plugin/`). `PluginArchives` (made with
`lcmd_core::plugins::archives`) holds the host and the ids of the plugins the user has
turned on, none at first, and checks that list before every request. Its `formats()`
are `ArchiveFormat`s, one for each type, for `VfsRegistry::set_plugin_formats`. That
can be called at any time: it replaces the formats of plugins only, and drops the
indexes they made and those of archives inside archives. Call it without formats before
the program ends, too, so that temporary copies are deleted. What follows from this:

- Formats of plugins come after all others, so content lcmd recognises is never
  handed out. `detect` compares the suffix, the signatures and the MIME type and starts
  nothing; `ArchiveFormat::index` is the first to talk to the plugin. With `check` it may
  answer `IndexBuilder::decline`, and `build_index` asks the next format.
- `ArchiveVfs::is_archive_name` knows the suffixes of plugins, the free function
  `vfs::is_archive_name` does not. Code that decides whether a file opens like a folder
  asks the registry's `archives()`.
- Listed members go through `IndexBuilder` like all others. `listing.rs` bounds the rest:
  messages (an empty one counts as a member), text, ids. Data goes through the member
  reader (size, CRC-32); `stream.rs` holds back the chunk that completes a file until the
  plugin has said that it is right, so an error after the last byte is an error of the read.
- A type with `local_path` gets the path of a local file, or a private temporary copy
  (`LocalCopy`), which the index keeps and deletes when it is dropped.
- A type that is `ordered` is read by `archive.extract`. A job that reads many files first
  calls `ArchiveVfs::start_pass`; as long as its result lives, `open_member` with the
  job's `CancelToken` takes its data from one request, whose files come in order. Unpack
  and Test read in the order of the archive; a copy goes in the order of the panel, and
  starts a new pass when that goes back. Files opened without a pass, as by a content
  search, take a request each.
- The plugin asks for a password during a request; the answer comes at once, from what
  lcmd knows, or is an error. The request then fails with the usual `PasswordError`, so
  the dialogs, retries and the password cache are those of every other archive, and no
  question is open while a plugin (and its silence limit) waits.
- Unpack and Test go through `ops/archive/browsed.rs`, which lists and reads by way of
  `ArchiveVfs` and writes with the extraction checks.

**Writing archives of plugins** (`lcmd-formats/src/archive/rewritable.rs`, `plugin/write.rs`;
`lcmd-core/src/fileops/ops/archive/plugin_write.rs`). A format with a `rewriter()` writes a whole
new archive for each batch of `Changes`; `ArchiveVfs::rewrite` and `create` do the rest:

- The changes are checked against the index first (`Plan`), so names that are taken, missing or
  shown in another way than stored never reach the plugin wrongly. They go to it as
  a stream of lines, as a message is limited to 1 MiB. Files to add are not copied: like the external
  7-Zip, the plugin gets their paths (through a link in a private folder when a path is not Unicode).
- The plugin writes into a private folder next to the archive (`.lcmd-part-…`). lcmd lists the result
  through the same format and compares it with the plan, copies the permissions, syncs, looks
  whether the archive is still the one it read, and renames. The request is waited for also after a
  cancel (`Settled`) before the folder is removed, or Windows could not delete it.
- Changes of one archive wait for each other. The new index goes into the cache, so a panel lists
  without asking the plugin again; a password stays known.
- Every change through `Vfs` (new folder, rename, a file written) is a batch of one. Adding and
  deleting many files use the jobs of ZIP archives (`AddToArchive`, `DeleteFromZip`), which make
  one batch. A Multi-rename makes one for each file.
- `FsInfo` says what the manifest allows: no capability, no command. For an archive that was not
  listed yet it says so without asking the plugin, as it is called on the main thread; the job
  finds what only the list shows (`deferred` folders).
- An archive never gets files with two passwords: the one given must open what is in it. Files
  for an archive with encrypted ones are refused when the type does not encrypt.

**File systems** (`lcmd-core/src/vfs/plugin/`). `PluginFileSystems` (made with
`lcmd_core::plugins::file_systems`) holds the host, the ids of the plugins the user has
turned on (none at first, checked before every request) and the saved connections. Its
`vfs()` is one `Vfs` for all places of all plugins; `VfsRegistry::register_scheme` gets it
once for the scheme `lcmd-plugin`. A place is `lcmd-plugin://<connection>@<scheme>.<plugin
id>/<path>` (`PluginPlace`), so it is a `Location::Remote` with everything that means for
jobs, search and the session, and no two plugins can want the same one.

- `NetworkLocation` saves a connection: the URI without `<connection>@`, the values of the
  form (`settings`) and answers to keep. `plugin_connection()` makes the
  `PluginConnection` for `set_connections`, `mount_uri()` the URI to open. The password
  comes from the callback `saved_password`, never from there.
- The user is asked only during `PluginFileSystems::connect`, on a worker thread, through
  the trait `Questions`. During other requests the plugin gets what is known, or an error
  for which `needs_connect` is true: the app then calls `connect` and tries again. A saved
  password that was refused is not tried again while lcmd runs. What the user wants kept
  is handed out by the next `connect` that succeeds (`Connected`).
- A password asked for with a `key` is an item of its own in the credential store
  (`network/keyed.rs`), under the location's id and a digest of plugin, file system and key.
  `NetworkLocation::keyed_passwords` lists the digests: nothing else is looked up, their
  number is limited, and all can be removed.
- `content.rs` chooses how a file is read: in parts (`ranges`), as a stream that turns into a
  temporary copy when a reader jumps, or whole into one first (`local_path`, and plugins
  that take one request at a time). The chunk that completes a file is held back until the plugin
  has said how long it was. Files to write to the last two kinds are collected and sent
  by the flush, which completes them for all.
- Plugins that take one request at a time get turns (`Turns`), for the file system or for each
  connection. A request that was cancelled keeps its turn until the plugin has answered it.
  A listing is received on a thread of its own, because scans list a folder from
  within the callback of the one around it.
- A plugin that ended, or says `unavailable`, gives the I/O error kinds of a lost
  connection, so jobs offer to try again. The next request starts the plugin.
- `FsInfo` comes from the manifest and starts nothing; the result of a listing can take
  abilities away for a folder and those in it.
- The host removes the passwords it gave a plugin from its errors, progress texts and
  standard error.
- In the app (`lcmd-app/src/plugins/`) one `PluginFileSystems` shares the host with the
  archive types; every registry gets the scheme, and no process starts before a place is
  opened or shown. `places.rs` turns `Questions` into dialogs on the main loop, keeps what
  was answered in the saved location, and reads saved passwords on the asking thread.
  It also keeps the names by which places are shown and typed (`name:/folder`); what is
  saved (session, bookmarks) is the URI. `Msg::LeavePlace` moves the tabs of a plugin
  that goes off.

Viewers (`kind = "viewer"`):

- `PluginViewers` (`lcmd-core/src/tools/plugin_viewer/`) knows from the manifests which
  files a plugin takes, without a process. `plugin_viewer::read` asks `viewer.picture` or
  `viewer.show` on the caller's thread and checks everything there: the numbers of a
  picture before memory is allocated, the length of its data, the kind of content against
  the manifest, and the limits of text, spans and tables.
- A picture becomes an `RgbaPicture` (or a PNG of the stated size) and goes the way of the
  built-in ones: turned, scaled and drawn by the image page. Text goes to a temporary file
  that the text view pages through, Markdown to a document view without a folder (so no
  local picture is loaded), rows to a `ColumnView`.
- In the viewer (`viewer_widget/plugin.rs`) a view is `ViewerMode::Plugin(n)`. A request
  runs on a thread of its own and is cancelled when another view or file is wanted; a late
  answer is dropped by its generation. A remembered view is stored by the plugin and table
  (`plugin.<plugin>.<id>`), so it falls back when the plugin is off.
- Thumbnails of plugins have workers and a queue of their own, so a slow plugin does not
  delay lcmd's, a time limit, and lcmd's own cache (keyed by the plugin's version too), not
  the shared freedesktop one: other programs could not make them again.
- The plugin gets a `path` only for a real local file. Members of archives and remote files
  are temporary copies or bytes in memory, which it reads with `read`.

Metadata providers (`kind = "metadata"`, fields of files):

- The manifest names the fields, so `FieldStore` (`lcmd-core/src/tools/plugin_fields/`)
  knows them without a process. The store holds the providers that are on and the values
  read, bounded in files and bytes and keyed by location, size and time. It never blocks:
  templates and `entry["plugin.…"]` read it, also while sorting.
- `FieldReader` asks `metadata.read` on threads of its own, a queue per provider, a few
  at once (one for `requests = "one"`). Dropping the last `FieldRequest` of a file takes
  it off the queue or cancels it. Values are checked by their type there; errors are kept
  like values, so a failing file is not asked again and again.
- In the app (`plugins/fields.rs`) a cell asks for its row and drops the request when it
  is unbound; a panel sorted by such a column asks for the whole folder and sorts again
  once all is read (`window/field_sort.rs`). The column editor, Properties and
  Multi-rename wait the same way. The main loop looks at open requests only while there
  are some.
- Only local files are read, as for the other details of files. Fields are named
  `plugin.<plugin>.<table>.<field>`, a reserved namespace of properties.

**Commands** (`lcmd-core/src/fileops/plugin_command.rs`, `lcmd-app/src/plugins/commands.rs`).
The manifests of the plugins that are on are registered as `plugin.<plugin id>.<command id>`
in the list of commands added at run time (`DynamicCommands`), so no process starts
for that. Command ids have no dot, which keeps the two parts apart. What a command is offered
for is decided in core (`applies`), for the palette, the context menu and the start of the
command alike; the toolbar has one action for all of them, so it is not greyed, and a command
that does not fit says why. `PluginCommandRun` is a job (`JobKind::PluginCommand`): it reserves
no location, as nobody knows what a program touches and a waiting command would hold up other
jobs (`jobs::overlaps` treats an empty list as overlapping nothing). The answer is checked and
cleaned in core (`CommandAnswer`): paths must be absolute, places must be the plugin's own.
The app shows it in the window that ran it, and does not navigate away from a folder the user
has gone to meanwhile. Choices to remember are kept until lcmd exits; passwords are not kept.

**Forms, settings and their passwords.** What a form is, and whether values fit, is in
`lcmd-plugin-protocol/src/form.rs`; the host checks everything again on its way to a plugin.
The app turns the feature `forms` on (`HostOptions::forms`).

- *The form builder* (`plugins/form/`): `FieldForm::new(&FormContent)` makes the rows of
  given fields, groups, first values and errors by field. It gives the values, tells of
  changes made by the user (`connect_changed`), checks them with the rules of the protocol
  (`check`, which marks the field and says where the focus goes) and takes errors by field
  (`show_error`). The form of a command, the form of a plugin's place and the settings of a
  plugin are made with it.
- *The form of a place* (`PluginForm`): `Look::Rows` keeps the rows of libadwaita for the
  plain kinds of fields. The passwords of fields are kept by the location's one choice;
  when its settings change, those of the form's fields stay and those a plugin asked for
  with a key of its own are removed, as they may be for another server. Settings count as
  unchanged when the plugin would get the same. The field a plugin blames for a failed
  connection is kept in memory and marked when the location is next edited.
- *The settings page* (`settings/plugin_settings_page.rs`) writes through
  `Config::set_plugin_value`, never a default. After a change `plugins::configure` gets the
  plugins with other settings from `SavedPluginSettings::replace`, reads again what
  `remembered_parts` names (archive indexes, columns, thumbnails, Quick View, tabs at their
  places or in their archives) and tells the open pages, so two windows stay in step. The
  key of a plugin's thumbnail includes a digest of its saved settings.
- *The form of a command* (`plugins/form_dialog.rs`): the question comes from the job's
  thread over the channel of `plugins/places.rs` with the request's cancel token, which
  closes the dialog when the job or the plugin ends. Each window shows one at a time.

- *Settings* (`lcmd-core/src/config/plugin_settings.rs`): `[plugin_settings."<id>"]` in
  `settings.toml`, and `[plugin_settings_here."<id>"]` in `machine.toml` for fields with
  `this_computer`. The sections are kept as they are in the file, also for a plugin that is not
  installed, a field it does not have and a value that does not fit. A value counts in either
  place, as a plugin may move a field; the next change moves it. A version of lcmd that does
  not know the sections keeps unknown ones in `settings.toml`, so they are put back into
  their files when these are read (`files::has_moved`).
- `SavedPluginSettings` (`platform/plugins/settings.rs`) is a snapshot of them for the host,
  replaced after a change of the configuration; nothing is locked while a plugin or a keyring
  works. `replace` returns the plugins that have other settings now, and `remembered_parts`
  says what of each is out of date: columns, views, listings of places or of archives.
- *Last answers* of the forms of commands: `[[plugin_answers]]` in `state.toml`, by plugin,
  command and form, never a password, bounded, the oldest dropped first. A job shows a form
  through `Questions::form`; `FormQuestion::start` says what the fields hold at first, and
  `AnswerMemory` takes the accepted answers until the app writes them once the job has ended.
- *Passwords of settings* (`network/plugin_passwords.rs`) are kept like those of locations and
  by the same setting. The id in the store is a digest of plugin and key, and encrypted text
  is bound to it. `PluginPasswords` lists them: `machine.toml` says which are in the
  keyring, and `[plugins."<id>"]` of `secrets.toml` has the encrypted ones. That name is one that
  older versions pass over in this file; they leave the passwords out when they save, rather than
  moving them to `settings.toml`.
- `Config::saved_for_plugins` lists all of this, also for plugins that are not installed.
- *Several passwords of a connection*: the first `secret` field is the location's own password.
  The others are kept like passwords with a key, under a key that no plugin may send
  (`form_passwords`), so a key of a plugin's choice never names a field.
- *A command and the folder it was started in*: only when the location of the panel is a place of
  the same plugin does the command get the settings of the connection and, with `of = "folder"`,
  its password (`place_of_command`). A known password opens no dialog; one that is typed
  then is for that command only.
- `merge_settings` puts an edited connection form into the saved settings without losing what
  the form does not know; `field_at_fault` gives the field a plugin blamed for an error.
