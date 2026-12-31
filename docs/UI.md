# UI and keyboard checks

The main menu is available from the menu icon at the left of the header bar or
with F9 (F10 is not bound by default); the separate horizontal menu bar is no longer shown. The navigation
toolbar shares that row alongside the menu, with the close button on the right.
There is no visible window title; the underlying title remains available to the
window manager and accessibility tools. Toolbar, function-key bar and command-line
visibility remain configurable. Hiding the toolbar leaves the menu and window
controls accessible, and long toolbars scroll horizontally in narrow windows.

Marked items use the mark color without changing text weight or dimensions in
full, brief, or thumbnail views. Preferences > Appearance sets it with a hex
entry (Enter or the apply button saves) and a color picker button, kept in
sync; text that is not a color shows the error style and is not saved.

The main menu (F9 or the hamburger button) is grouped as Files, Mark,
Commands, Show, Left, Right, Network, Configuration and Help. Show contains
application-wide visibility toggles and the command line/terminal. Configuration
contains Preferences and the panel layout choice (Automatic, Horizontal,
Vertical); Help contains Help (opens in browser), Keyboard shortcuts, Quick tour, Open log folder (command
`open-diagnostics-folder`; insensitive until the diagnostic log is on or its
folder exists; opens the log folder, on Windows also the crash dump folder, as
tabs of the active panel), on Windows Check for updates… (command `check-updates`; absent elsewhere), Donate with GitHub Sponsors and Donate with Ko-fi (they open the page in the browser; also rows under Details in About) and About (its Troubleshooting section shows the
header of the diagnostic log and the latest breadcrumbs as debugging
information; *Third-party licenses* (a row under Details, and a link on the legal page)
leads to a searchable list of the libraries and crates, built only then: type to search by name or license, Down and Enter
open a component's license, source code and license files, Escape goes back).
The top-level Left and
Right menus have three labelled groups for that panel: View (Brief, Full,
Thumbnails, Miller columns, Custom, Quick view), Hidden files, Sort by (Name, Extension, Size,
Date) and Order (Ascending, Descending). Their checks follow that panel's
current tab, including the sort direction, even when the other panel is active
and after column-header clicks or sort shortcuts. Choosing an already active sort
column in the menu keeps the order (the sort shortcuts and column headers still
toggle it); use Order to change direction. In vertical layout these menus are
named Top and Bottom, including automatic narrow-window layout. Quick view from a
side menu stays on that side and previews the opposite panel; Ctrl+Q and
configurable toolbar commands retain their active-panel behavior. In the
Keyboard shortcuts screen "Quick view" is listed with the other Display commands.

The preview has a one-line header: "Quick view", the name of the shown item
(ellipsized in the middle in a narrow pane) and a close button whose tooltip
gives the key of the command.

With a Quick view shown, Tab (the "switch-panel" command) moves the keyboard
focus into the Quick view instead of switching panels: the view stays on its
side and the active panel does not change, so the arrow keys, Page Up/Down,
Home/End and the viewer's own keys (1 to 5, W, F, and N and P for the next
and previous file) act on the preview. Tab,
Shift+Tab and Esc go back to the panel, on its cursor row; Ctrl+Q closes the
Quick view and also returns the focus to the panel. Other commands (F3, F5,
Enter, ...) are not run while the preview has the focus. Without a Quick view,
Tab switches panels as before. When the preview has nothing to focus (a
message, still loading) Tab does nothing. This works for local files, archive
members and remote previews, in every mode. GUI tests:
`tab_moves_into_a_local_quick_view_and_back`,
`tab_moves_into_a_quick_view_of_an_archive_member`,
`tab_without_quick_view_still_switches_panels` (`viewer/tests/viewer_tests.rs`).

Appearance > "Hide the cursor in the inactive panel" (`appearance.hide_inactive_cursor`,
on by default) draws the cursor row only in the active panel, in every view
(Full, Brief, Thumbnails, Miller columns and the virtual listings), so that
just one row looks current. It applies immediately: the window gets the
`hide-inactive-cursor` class and the outer panel the `inactive` class, and the
rules in `resources/style.css` remove the selected background of rows in an
inactive panel. The cursor itself is kept (Tab shows it again at the same row)
and marks stay visible in both panels. Turn it off to keep the highlight in
both panels.

Appearance > Skin chooses "Follow desktop" (`desktop`, the default), "Adwaita",
a built-in skin or a folder in `skins/` of the configuration folder, with
"Open skins folder" (a new tab in the active panel) and, when the skin in use
has problems, a row "Problems in the skin" that lists them (a toast says that
there are some). The colour scheme, accent colour, mark colour, fonts, both icon
themes and layout density each have the value "From the skin", their default;
any other value wins over the skin. The skin's folder is watched and a saved
file is applied at once. See [the skins guide](guide/skins.md). GUI tests:
`appearance/tests/skins_tests.rs`.

"Add skin…" (beside "Open skins folder"; also the command `app.add-skin`, with
no menu item or default shortcut) asks for "Choose archive…" or "Choose folder…", as one
file chooser cannot offer both. Reading runs on a worker thread; a "Reading the
skin" question with Cancel appears when it takes long. The next question says
what the skin holds, what is left out and what is wrong with it, with "Add", or
"Keep both" and "Replace" when you have a skin of that name. The same question has the check
"Use it now" (on); without it a toast says that the skin was added (a replaced skin that is in
use is applied either way). "Remove
skin…" (a row of Preferences, usable while you have skins of your own, and the
command `app.remove-skin`) asks which one and moves its folder to the trash, or
deletes it with `general.use_trash` off; removing the skin in use goes back to
"Follow desktop". See [adding and removing
skins](guide/skins.md#adding-and-removing-skins). GUI tests:
`appearance/tests/skin_add_tests.rs`.

Five skins are [built in](guide/skins.md#the-built-in-skins): Ledger, Linen,
Blossom, Pixels and Pitch black. Their files are in
`lcmd-app/resources/skins/<id>/`; their names are translated. GUI tests:
`appearance/tests/builtin_skins_tests.rs` (no problems in any skin and mode,
Ledger's font against the user's, Pixels' icons in whole pixels, and the
screenshots, with `LCMD_SHOT_DIR=dir`) and the
`contrast_audit_builtin_*` tests.

A skin's [pictures](guide/skins.md#pictures-images) are backgrounds: behind the
window, the header bar and each panel's lists (which do not scroll them), and
border images of ordinary, toolbar and function-key buttons. They take no
pointer events and change no sizes. Its [`icons/`](guide/skins.md#icons-icons)
replace icons of the system theme while the icon theme settings say "From the
skin". High contrast shows neither. GUI tests:
`appearance/tests/skin_pictures_tests.rs` (with `LCMD_SHOT_DIR=dir`,
`--filter screenshots_of_picture` saves pictures).

"Follow desktop" reads the look of KDE Plasma, Dux (DankMaterialShell) and Windows
([what is read](guide/skins.md#follow-desktop)) and applies changes of their
files at once; the subtitle of the Skin row says "Follows KDE Plasma." or
"Follows Dux (DankMaterialShell)." or "Follows Windows." while it does. Windows has
no files to watch: it is read again when a window becomes active or
libadwaita's style changes. GUI tests with an invented registry, on every
system: `appearance/tests/windows_look_tests.rs`; with invented homes:
`appearance/tests/desktop_look_tests.rs` (`--filter follow_`; with
`LCMD_SHOT_DIR=dir`, `--filter shots_of_the_desktop_looks` saves pictures).

Appearance > Layout density chooses From the skin, Regular or Compact and
applies immediately. Compact sets the `compact` style class on the main window;
the rules under `.compact` in `resources/style.css` reduce margins, paddings and
spacing of the header bar and toolbars, panel toolbars, file-list rows and
column headers (Full, Brief and Thumbnails), tabs, status lines, the command
line, popovers, and dialogs and preferences shown inside the window. Font and
icon sizes are unchanged. Full and Brief rows also use a minimum height 8 px
lower than Row density asks for. Separate windows (viewer, search, synchronization, properties and the
progress window) keep the regular spacing. Spacing that compact mode reduces
belongs in style.css rather than in widget margin or spacing properties, because
CSS margins and border-spacing add to those properties.

Appearance > Fonts has four rows, each with Choose... and Reset. A setting is a
struct, `appearance.fonts.<name> = { family = "DejaVu Serif", size = 11.0 }` (size
optional); an empty family (the default, "From the skin") is the skin's font or
else the system font, and `family = "system"` ("System default") is the system
font whatever the skin says. Changes apply live. A plain string, as in a pre-release version, is still
accepted on load.

- File list font (`file_list`): panels in the Full, Brief, Thumbnails and Branch
  views, column headers and the inline rename (F2) editor. The `lcmd-file-list` class
  on the list widgets carries a CSS provider, the fixed Ext/Size/Date/Attr column
  widths are recomputed measuring with the configured font (`appearance/font_settings.rs`),
  and rows grow with the text (the row-density and compact minimums still apply).
- Viewer font (`viewer`): the text and hex views of the viewer and quick view.
  The system default is monospace.
- Terminal and command line font (`terminal`): `vte::Terminal::set_font` on the
  open and every later terminal, and the command line entry. The system default is
  the VTE default / monospace.
- Path bar and status bar font (`interface`): the path bar and the status line of
  each panel, as one setting ("interface details") rather than two. Other
  interface text (menus, toolbar, dialogs) is not covered: it follows the desktop
  font, and changing it piecemeal fights libadwaita's sizing.

The Viewer and Terminal rows open the picker with the Monospace filter selected.

"Choose..." opens the font picker: a search entry, All / Sans-serif / Serif /
Monospace filter buttons, and the families, each drawn in its own font, with
"System default" and the generic Sans, Serif and Monospace families at the top. A
size spin button and a sample line preview the choice. Typing searches, Up/Down
move the selection (also while the search entry has focus), Enter chooses, Esc
cancels. Monospace comes from `pango::FontFamily::is_monospace()`. Pango and the
vendored crates expose no serif/sans information, so `lcmd_core::fonts::classify`
decides from the name: monospace flag or a word like Mono/Courier gives
Monospace; a name containing "sans" is Sans-serif; a name containing "serif" or a
well-known serif word (Times, Georgia, Garamond, Cambria, Palatino, Charter,
Merriweather, ...) is Serif; everything else is Sans-serif.

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd file_list_font -- --ignored --test-threads=1
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd picker_filters -- --ignored --test-threads=1
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd viewer_terminal_and_interface_fonts -- --ignored --test-threads=1
```

Preferences is an in-window `adw::Dialog` (libadwaita) holding an
`adw::NavigationSplitView`. The sidebar is a `gtk::ListBox` with the
`navigation-sidebar` style, one entry (icon and full label) per section. The
content is a single `gtk::ScrolledWindow` with an `adw::Clamp` around a box that
has the `preferences-content` class: per section a heading (with that section's
"Reset to defaults") and its `adw::PreferencesGroup`s. A `gtk::SearchEntry`
above the list filters it; a section name match shows the whole section, and
the no-match state is an `adw::StatusPage`. Activating a sidebar entry runs an
`adw::TimedAnimation` on the scroll adjustment, and scrolling by hand
highlights the last section whose heading has reached the top of the viewport
(the clicked section stays highlighted until the next manual scroll, because the
last sections are too short to reach the top). Rows are hidden with
`set_visible`, never rebuilt, and the editors that are several widgets (view
modes, entry colors, file associations) are shown or hidden as one block.
An `adw::Breakpoint` collapses the split view at 640 px so the sidebar and the
settings become two pages. Spacing lives in style.css (`.preferences-content`,
`.preferences-section`, with `.compact` variants).

A column with a threshold (`hide_below`) is shown only while its panel is at
least that many logical pixels wide. `lcmd_core::visible_columns` decides;
`panel/column_fit.rs` follows the panel width from the layout phase of the
frame clock and shows or hides columns in the same frame, so there is no
flicker and nothing runs while the window is idle. Widths, order and sorting
are left alone (the header arrow returns with the column), the Name column
takes the free room, an Ext column hidden this way leaves the extension in the
Name column, and Comment and Owner data are not read for a hidden column.

Hidden files (`miller::is_hidden`: the hidden attribute, or a dot name off
Windows) get the class `hidden-file` on their row in every view. state.css
fades the row's text colour to 0.8 (also the one a skin gives the cursor row;
the contrast audit checks both) and the icon to 0.6; a mark and a colour rule
set a colour of their own and win. A mark wins over every colour rule and over
the colour of the Git symbol (`.entry-row.marked` in state.css). A broken link
is dimmed already and gets no second dimming. Without a Unix mode the Attr
column shows R, H and S.

Independently of the thresholds the Name column keeps room for about 14
characters (`column_view::name_column_minimum`; `columnview .name-cell-label`
in style.css). `lcmd_core::narrow_columns` first gives every column with an
automatic width its compact width (content and header without the slack; never
measured from the listing), then hides columns: higher `hide_below` first, then
custom (the rightmost first), Comment, Owner, Attr, Git, Date, Deleted, Ext,
Size, Original location (in the trash; its compact width holds both ends of a
path, and with room it shares the free width with Name).
A width set by hand (configured or dragged) is never changed, and neither the
compact widths nor the hiding is written to the configuration. Where widths set
by hand still leave no room, the list scrolls sideways.

The "View modes" group (`settings/panel_view.rs`) has a chooser of the view and
one row per column: a check box with the title of the column header, Move column
up and Move column down (insensitive at the ends; the focus stays on the button
used), the width, labelled "Width (0 is automatic)", and, for every column but
Name, "Hide below" (the tooltip says that 0 is never). A caption above the rows gives the width of the
two panels as it was when the page opened. Rows are also reordered
by dragging. For a custom view (every id but `full`, `brief`, `thumbnails` and
`miller`) a "Name" entry row with an apply button renames it (the id stays; an
empty name is refused) and its "Remove view" button removes it at once (with
Undo, see "Removing entries of the settings"); the chooser then shows the next
custom view, or the one before. Tabs of every window, background and
closed ones and those of a restored session included, that show a view which is
gone go back to Full. In the Left and Right menus the custom views are listed by
name in place of "Custom view", which stays only while there is none; that
command (Ctrl+Shift+F1) shows the first custom view, or the next one while a
custom view is shown. Tests: `settings::gui_tests::view_mode_tests`.

Every setting in the schema has a reader in the application: the table
`SETTING_READERS` next to the schema (`lcmd-core/src/config/settings.rs`) names
it, and a test fails when a key is shown in Preferences without an entry or the
table lists a key that is gone. Settings that apply only later say so in their
description ("Applies the next time ..."). `general.use_trash` off makes Delete
(F8) permanent: the confirmation then reads "Delete N items permanently?" and
offers no trash button; with it on the dialog reads "Move N items to the trash?".
Shift+F8 stays permanent either way. The F8 question with a trash button also has the
check "Always move to the trash and don't ask again" (unticked), which switches
`general.confirm_delete` off when the answer is "Move to trash". Shift+F8, and a delete without a trash
(server, archive, administrator mode), have no check and ask whatever the setting says. Tests:
`operations::tests::the_trash_question_can_switch_itself_off`,
`operations::tests::use_trash_setting_decides_between_trash_and_permanent_delete`,
`operations::tests::file_operation_settings_apply_to_the_next_operation`.

Preferences > Toolbar and buttons (`settings/toolbar_editor.rs`) has two groups. "Toolbar buttons"
lists the current toolbar in order, one `adw::ActionRow` per entry (drag handle, command icon, title,
category; the view mode menu is the row "View mode menu"), with the suffix icon buttons Move up, Move
down (insensitive at the ends) and Remove from toolbar. A row is also moved with Alt+Up / Alt+Down while
it or one of its buttons has the focus, or by dragging it (`gtk::DragSource` on the row, a
`gtk::DropTarget` per row; the accent line above or below the row under the pointer is the drop
position). After a move the focus stays on the moved row (or on the button that was used). An empty
toolbar shows "No buttons in the toolbar". "Restore default buttons" asks for confirmation. "Available
commands" lists the commands that have a toolbar button and are not in the toolbar (registry order, the
category as subtitle) with an Add to toolbar button that appends the command and moves the focus to the
next available row; the "Filter commands" entry narrows the list by title or category. Every change is
saved at once and the real toolbar is rebuilt from `toolbar` (the same list of command ids as before;
aliases such as `back` still resolve, and a command can be in the toolbar only once).

Ctrl+Enter in a panel appends the name of the item under the cursor to the
command line and Ctrl+Shift+Enter appends its full path (commands
`panel.insert-name` and `panel.insert-path`, rebindable). The word is
shell-quoted only when needed (single quotes, `'\''` for an embedded quote;
fish escapes with backslashes), followed by one space; a single separating
space is added first unless the text is empty or ends in whitespace. Text is
always appended at the end, never replaced, and focus stays in the panel so
more names can be added. The `..` row is ignored. For archive and remote items
the "full path" is the location as shown in the path bar (`/a/x.zip!dir/f`, or
the URI). A hidden command line is shown (without focus). In dialogs and in the
command line itself Ctrl+Enter is not intercepted.

Ctrl+E shows the command line when hidden and focuses it; Escape returns to the
active panel and keeps the typed text and cursor position, which Ctrl+E brings
back unchanged (only running a command with Enter clears it). Running a command, including a `cd` the command
line handles, also returns focus to the active panel's list unless Terminal >
Keep focus in command line after running a command is on (applies
immediately); a failed `cd` keeps focus in the entry, and empty Enter does
nothing. Typing in the file list still searches names
(type-to-search; the typed text is forgotten after two seconds and when the folder
changes), so printable keys are not redirected to the command line.
The entry has no path label before it; its tooltip ("Runs in <folder>") names
the active panel's folder and follows panel changes.
Commands from the command line run in the background shell. When one finishes,
`terminal.command_line_output` (Terminal > Show terminal after a command line
command: Don't show output, Show output on error (default), Always show output)
reveals the split terminal without focusing it (`Window::command_line_finished`);
the exit status comes from the prompt report of the shell integration
(`#lcmd-status=N`), and a shell without integration only supports "always".
Ctrl+O replaces the
panels, command line and function-key bar with the shell (the header bar stays)
and focuses it; Ctrl+O again restores them and focuses the active panel.
Escape is left to the shell. Show > Terminal (Ctrl+`) is the split terminal;
pressed in the full-size shell it shrinks it to the split. The show-toolbar,
function-key bar and command-line toggles still save their state while the
full-size shell covers the bars.

Nothing is typed into the shell while a program runs in it (ssh, vim, less,
python, a build, a nested shell, or a program started with `exec`). The shell
integration (bash `PS0`, zsh `preexec`, fish `fish_preexec`) marks a command's
start and its next prompt with OSC 7 reports (`#lcmd-busy`), and the terminal
also checks that the shell is the foreground process group. While busy, panel
changes are remembered (only the latest folder) and the shell changes
folder once, when its prompt returns; OSC 7 reports of other hosts (an ssh
session) or from a busy shell never move the panel; and a command from the
command line is refused with a "terminal is busy" message and stays in the
entry, so it is not typed into the running program (use the terminal itself
for that). A shell without integration (custom arguments, other shells) relies
on the foreground process group check only.

On Windows a shell may be the login shell of a WSL distribution
(`terminal.shell = "wsl:NAME"`). `lcmd_core::wsl` reads the list from the
registry only, so that looking starts nothing, and translates paths with the
drive mounts the shell reports; `terminal/wsl.rs` starts it with `wsl.exe`,
`WSLENV` carrying the integration. The reports are window titles, each the last
title of its prompt (the Windows console forwards no title that another follows
at once). A panel folder the distribution cannot reach is said once in a notice,
nothing is typed, and the command line refuses commands (not `cd`) until the
folders agree again. `\\wsl.localhost` folders are never looked at on the main
thread. Only the terminal panel, the command line and inserted names use the
distribution; a user command set to run in the panel gets an external window
(`tests/wsl_shell_tests.rs`, with a stand-in for `wsl.exe`).

Thumbnails are available from Left/Right > Thumbnails or Ctrl+Shift+F2. They also
show images inside archives and disk images (ZIP, TAR, 7z, RAR, ISO/UDF/CUE discs,
floppies, partitions of virtual disks): the previews are made in the background
and kept in lcmd's own cache (`$XDG_CACHE_HOME/lcmd/thumbnails`, at most 200 MiB),
not in the shared thumbnail cache. Images larger than 32 MiB and members of
password-protected archives keep their icon, and a thumbnail never asks for a
password. Preferences > Archives > "Thumbnails inside archives and disk images"
(`archives.thumbnails`) switches it off; it applies to folders shown from then on.
The GUI test `archive_thumbnails_tests` checks it (run each test in its own process
with `tools/test-in-container.sh --ignored --filter archive_thumbnails`;
`LCMD_SHOT_DIR=DIR` saves light and dark screenshots).

Every format the viewer shows gets a thumbnail (see "Image formats" there). A file without a decoder
keeps its icon, and one that could not be decoded is not tried again until it changes or lcmd is
restarted.

The thumbnail size (`appearance.thumbnail_size`: 48, 64, 96, 128 by default, 160,
192, 256, 384 or 512 pixels; other values are read as the nearest step) is set in
Preferences > Appearance > Thumbnail size and by the commands "Larger thumbnails"
(Ctrl+plus, Ctrl+=, Ctrl+keypad plus), "Smaller thumbnails" (Ctrl+minus, Ctrl+keypad
minus) and "Default thumbnail size" (Ctrl+/, Ctrl+keypad divide), also in the Show
menu and the command palette. They save the setting and apply to both panels and all
tabs at once; the tiles are bound again, the cursor keeps its row and the focus, and the
grid scrolls to keep it in view. The commands belong to the window like the other
shortcuts, so a text entry (path bar, Quick filter, dialogs), the embedded terminal and
a focused Quick View keep Ctrl+plus, Ctrl+minus and Ctrl+/ for themselves, and the
viewer window and its zoom are unaffected; outside the Thumbnails view the commands
only show a notice. Thumbnails above 128 pixels use the freedesktop "large" (up to 256)
and "x-large" (up to 512) flavours (`large/` and `x-large/` beside `normal/`, in the
shared cache and in lcmd's own cache for archive members, each folder pruned on its own
at 200 MiB for the latter): the flavour is read if it is valid and made once otherwise,
then scaled to the tile, so changing the size inside a flavour never makes a thumbnail
again. The GUI tests `thumbnail_size_tests` check the keys, the bounds, the Preferences
row and the entries. Ctrl+B
opens a recursive Branch view that streams in while scanning and notes skipped
folders, unscanned mounts or truncation in the status line; Ctrl+B again
returns to the folder. Branch rows show their path relative to the branch
root in the Name column (long paths are shortened at the start so the file name
stays visible; the tooltip has the full path). The view uses the panel's
sort, also when you change it: sorting by name orders by the full path
(a folder's items stay together and its content follows it; folders first
within each level when that option is on), other columns sort as usual with
ties broken by path. The quick filter matches the file name only; rename, F3
and file operations act on the real entry. Appearance > Entry colors edits
ordered filename masks and palette colors; the first match wins. F1 (command
"Help (opens in browser)", also the first item of the Help menu; "Help" on the
function-key bar) opens the user guide, `docs/guide/README.md` of the package's
`repository`, in the default browser (through GIO, so the portal in a Flatpak).
If that fails, a question shows the reason and the address, selectable, with
"Copy address" as its default answer. Keyboard shortcuts (Help menu, Ctrl+?) lists each key
of a command in its own row (the second key of Rename, Shift+F6, is listed as
"Rename (second shortcut)") and displays the
configured bindings in two columns that scroll (at most as large as the window
below; Up, Down, Page Up, Page Down, Left and Right move). A long group goes on
in "(continued)" groups, and the keys of Multi-rename have a group of their own.
The groups are by category (File operations, Clipboard,
Open/view/edit, Archives, Navigation, Tabs, Panels, Selection, Search and
compare, Terminal and command line, Display, Window layout, Application) in
the registry's logical order; Ctrl+? can be reassigned. Preferences has Ctrl+, by
default; when the keymap or a command of the user's own already has that key, the
default is dropped (`command_surfaces::bindings_of`). A panel command bound to a
letter or digit without a modifier is allowed, but its row on Preferences >
Keyboard is marked and says that typing it in a panel no longer looks for a file
by name. Main menu items show
the first binding of their command (display-only `accel` menu attributes, so
the window's shortcut controller stays the only handler) and follow keymap
edits immediately; Left/Right menu items show none because they act on that
side, not the active panel. The
function-key bar shows F1 to F10 slots: each slot is the first command (registry
order) whose effective bindings include that plain F-key, labelled with the
command's short title, and slots without a command are hidden (so the default
bar shows F1 to F9, with "F2 Rename"). It updates live with keymap edits and a button runs
the command currently bound to its key; there is no separate bar layout setting
(`button_bar` in old configs is ignored).
Slots that do not fit the width of the window go to a further line, so no label
is cut off.
On upgrading an older configuration, the exact previous default bar gains Help
and Menu once. Other saved bar layouts, including empty bars, are left unchanged.
An intentionally customized bar identical to the former default is
indistinguishable from that default; it can be restored in Settings afterward.

## Empty folders

A folder that was read and has nothing in it says "This folder is empty" in the
middle of its panel, in every view; the `..` row stays usable and clicks go
through the sentence. A folder with only hidden files, while they are not shown,
says instead how many there are and which key shows them (the configured one; no
key is named when the command has none). A results or branch view speaks for
itself. GUI test: `empty_folder_tests`.

## Quick tour

Five steps on a card in the main window (`window/quick_tour.rs`): the two
panels (it frames the inactive one), copy and move (the function-key bar),
Places (the button of the active panel), the menu and command palette, and help
(both at the main menu button). Where the target is not shown (bar turned off,
one panel only, Quick View) the frame goes to the active panel, and the text
says what is true then; without any target (a tool over the panels) the card is
in the middle. Shortcuts in the texts are the configured ones; a command without
a key is named by its menu or button instead.

It comes by itself only at a plain start (no path to open, no screenshot,
self-test or scenario) of a new user: no settings file, remembered state or
session from before (`ConfigStore::is_first_use`, asked before anything is
written). It waits for the first listing and for any dialog at the start.
`general.tour_shown` in `state.toml` is written when it is shown. The command
`help.tour` (Help menu and palette, no key) starts it at step 1 in any state.

The card has the dialog role; each step is announced with its title, number and
text. "Next" ("Done" on the last step) has the focus, Tab and the arrow keys stay
on the buttons, Escape leaves at any step, "Skip" on all but the last, "Back" is there from the
second step on; the last step has no "Skip", which would do what "Done" does.
While it is shown the window behind gets neither keys nor clicks (quitting
still works), except that the window's own buttons close, minimize and maximize
it and the empty parts of the title bar move it. The frame around a target is
dashed and thicker than the solid frame of the active panel. Afterwards the focus is in the active panel's
list.

The card is a child of the window's overlay rather than a `GtkPopover`: it
cannot leave the window, is placed by the same code on Wayland, X11 and Windows
(below or above the target, inside a large one, else where it covers least, also
at 360 x 500) and needs no popup surface that could lose or grab the focus. It
is not animated, so the "reduce animations" setting needs nothing.

## After a crash

The next start after a crash (`lcmd_core::diagnostics::run`,
`diagnostics/crash.rs`) shows one toast, "lcmd closed unexpectedly last time.",
with "Details…". It stays until closed, and later toasts go in front of it. It
waits for the first listing and any dialog, and the quick tour waits for it.
"Details…" opens a question dialog (`crash-dialog`): what kind of record there
is, where a memory dump is, how to report and what the report may name; the
address of the issues page in a row with "Copy address"; and Close, "Open log
folder" (only when there is one) and "Save report…". After saving, or when no
file is chosen, the dialog comes back. GUI tests: `crash_tests`; the running
program: `lcmd-app/tests/crash_report.rs`.

## Unfinished files of an earlier run

When an earlier run ended in the middle of a job, one toast says what became of
its partial files (`operations/unfinished.rs`), with "Details", which opens the
dialog of a failed job (`failure-details`) with every path. It stays until
closed, later toasts go in front of it, and it waits for the first listing and
any dialog. Without such files nothing is shown. GUI tests:
`operations/tests/unfinished_tests.rs`.

## The target folder of Split, Combine, Encode and Decode

Their folder field is the history entry of Unpack, with the history of Copy and
Move (name masks left out), which read a typed folder the same way: relative to
the active panel, `~` or a server address. The history keeps the whole path. A
folder that is not there is made by the job (`making_folder`); a local file in
the way is said in the dialog. Code: `folder_field` and `when_folder_usable` in
`operations/split_dialog.rs`; GUI tests:
`operations/tests/target_folder_tests.rs`.

## Copy and Move without the box

The Copy and Move forms have the check "Always copy to the other panel and don't
ask again" (and "Always move …"), saved as `file_ops.confirm_copy` or
`file_ops.confirm_move` when the form is confirmed, never on Cancel. It is shown
while the setting asks and the items could go at once: the other panel on screen
(both panels, no quick view), its folder local or remote and not the folder of
any item, and the items not inside an archive. With the setting off, F5/F6 start
the job at once in that case, with the preferences' options, into what the form
would propose; a local folder that is gone or does not answer within a quarter
of a second opens the form instead. The commands "Copy with options" and "Move
with options" (`file.copy-options`, `file.move-options`; Files menu and command
palette, no default shortcut) always open the form. F5 into an archive that is
rewritten as a whole has no form, as before. GUI tests:
`operations/tests/quick_transfer_tests.rs`.

## Window types and layout

Every window and dialog of lcmd belongs to one of the types below and follows
the rules of its type. The shared code is `dialogs/question_dialog.rs` (the question
dialog) and `dialogs/dialog_defaults.rs` (widths `FORM_WIDTH`, `WIDE_FORM_WIDTH`,
`LARGE_WIDTH`, `QUESTION_WIDTH`, the helpers below, Enter and Escape
wiring). A new dialog picks its type first and uses these helpers; it does not
set widths, headings or button rows by hand. Widths are content widths in pixels; the
dialog shrinks to the window on a narrow screen (an `adw::Dialog` never grows
beyond its parent).

| Helper (`dialogs/dialog_defaults.rs`) | What it gives |
|---|---|
| `form(title, body, width)` | the dialog of a form and its content box: margins, heading and, when given, a text below it |
| `scrolled_form(title, width)` | a form that can be taller than the window: the dialog grows when a section opens, up to the window, then its content scrolls and the buttons stay in view |
| `form_content(title, body)`, `heading(text)` | the content of `form` for a form that arranges it itself |
| `caption(text, field)`, `group_caption(text)` | the dim caption above a field, which is its mnemonic widget; the plain one above several checkboxes |
| `button_row()` | the row of buttons at the bottom |
| `set_dialog_default(dialog, button)` | Enter from the fields runs the action |
| `initial_focus(dialog, field)` | where the dialog starts, when that is not the first focusable widget: the answer field of a question, the first field below a read-only row |
| `show_whole_choice(combo)` | an `adw::ComboRow` whose chosen value is not cut to "Sam…" in a narrow window |

`dialogs/dialog_defaults.rs` has a test that keeps `adw::AlertDialog` and the
classes `title-2` and `title-3` out of every file but the question dialog and
the helpers themselves; nothing is added to those exceptions.

A dialog has few buttons: three where possible, never more than four, on one
row. Variants of one action are a drop-down, and the one button that carries it
out is named after the choice ("UI guidelines" in
[ARCHITECTURE.md](ARCHITECTURE.md)). Where lcmd does not decide how many
answers there are (a server's or a plugin's question, "drive in use"), up to
four are buttons; with more, the safe one stays a button and the others are in
a drop-down with one button named after the choice
(`QuestionDialog::add_capped_responses`).

The question about a failed item of a job says known failures (connection
lost, no answer, refused, no space, no permission, …) in one sentence
(`lcmd_core::plain_error`); the technical text is under "Details", where it can
be selected or copied. Other errors show their own text.

Why not `adw::AlertDialog` for everything: it stacks its answers vertically as
soon as there are more than two; `prefer-wide-layout` (libadwaita 1.6, so
available) only asks for a horizontal row "when possible" and a somewhat wider
dialog, it gives no control over the width and no guarantee for three to five
answers, and it stays narrower than a form such
as Copy (F5). A confirmation next to the Copy dialog looked like a different program.
lcmd therefore builds every question on `adw::Dialog` (`QuestionDialog`, same
API as `AlertDialog`), so the layout is the same whatever the answers.
No `adw::AlertDialog` is left.

| Type | Examples | Widget | Width | Height |
|---|---|---|---|---|
| A. Question | delete and empty trash, overwrite conflict, operation error, read-only folders, not enough free space and files too large for the destination (Cancel is the default; `--ignored --filter free_space_tests`), save changes, discard changes, replace and delete in Synchronize, "Secret required", "Remove saved location" (only a location with a saved password), help | `QuestionDialog` (`adw::Dialog`) | 560 (`QUESTION_WIDTH`) | Natural; message wraps |
| B. Form | Copy/Move (F5/F6), Unpack, Pack, Split/Combine, Encode/Decode (their path fields are history entries, see below), Create link, New file, New folder, Rename, Checksums, Find duplicates, Disk usage, archive password, select/unselect/filter pattern, Connect to server, Open with, font chooser, saved-location editor | `adw::Dialog` with a `.dialog-content` box | 480 (`FORM_WIDTH`); 520 (`WIDE_FORM_WIDTH`) with a list, a preview or long paths; 640 (`LARGE_WIDTH`) with several pages or a file list | Natural; a list inside scrolls (max about 60 % of the window) |
| C. Progress | copy/move/delete/pack progress window | `gtk::Window` (modal-free, may go to the background) | 480 | Natural; fixed by ellipsized labels |
| D. Tool | Search, Synchronize, Multi-rename, Viewer, Compare files, Preferences; Properties, Keyboard shortcuts | a page over the panels or a window of its own (see "Inline tool pages"); Properties is a large `adw::Dialog` | Saved or sized for content (760 to 1280); never smaller than 480 | Resizable, remembered |
| E. Notice | "Nothing to do", copy finished, short errors | `AdwToast` (not a dialog) | n/a | n/a |
| F. Error needing a decision | operation error with Skip/Retry/Abort | Type A | 560 | as A |

The delete question lists the first 8 names and ends with "and N more".

A name field says why the name is refused while it is typed: an `error` label
under the field (an alert for screen readers, also the field's accessible
error message), and the confirming button stays insensitive; an empty field
nothing was typed in yet shows nothing. The inline rename editor shows the
reason on a line between the list and the status bar (not a popover: the name
column can be very narrow). Names are checked
against the rules of the folder's file system and the names its listing holds,
never by a lookup per key (`dialogs/name_field.rs`, `lcmd_core::name_problem`).

The questions about a taken name ("File already exists", "Folder already
exists", "Name already taken") have three answers: **Abort**, **Skip** (the
default, focused, so Enter never replaces anything) and one button that carries
out what the drop-down **Action** says and is named after it. The actions are
those the job can carry out: Overwrite (for two folders "Merge and
overwrite"), Overwrite if newer, if smaller, if larger, Skip if same size and
date, Resume, Rename, Rename
existing; "Name already taken" has the two renames only (for an item onto
itself, **Rename** only). Copy, move and restore from the trash ask it where
nothing can be replaced (`Blocked`; copy and move also instead of carrying out
an "Overwrite" chosen in advance, `fileops/ops/blocked.rs`). Resume is preselected
when it is offered, else Overwrite (Rename for "Name already taken"). The name
field is sensitive only for the two renames; with a name typed, Enter gives the
chosen rename. The button is as wide as its longest action, so nothing moves
when the choice changes, and its label wraps in a narrow window. A question that
moves to another window keeps the action, the name and "Apply to all". The lines
for a folder show its time and no size (what a file system reports for a folder
is not the size of its content). Code: `operations/conflict_choice.rs`; tests:
`tools/test-in-container.sh --ignored --filter conflict`.

**Skip if same size and date** (`Answer::SkipSame`, the policy
`skip_same`) is offered where the job can compare both sides
(`ConflictOffers::same`: copy, move, restore from the trash, unpack, adding to
an archive; not links or the parts of a split). It compares size and time, never
contents; times are equal within the coarser `mtime_resolution` of the two file
systems; an unknown size or time, or a link, is not the same
(`conflict::same_size_and_time`). The job does it, not the dialog
(`JobCtx::ask_conflict_offering`): identical files get no question, a folder is
merged, and a file that differs is asked about without the choice. "Apply to
all" on that second question holds for the files that differ only. Choosing it
for one file that differs, without "Apply to all", asks again about that file.
Tests: `tools/test-in-container.sh --filter skip_the_same`,
`--ignored --filter the_same_files_are_skipped`.

**Retry** on an operation error first connects again any server of the job (the
failed item, the job's folders) that is not connected, as a `GVfs` mount that the
server dropped is not: with the saved login, else with the password dialog. The
progress window stays hidden meanwhile. A cancelled or failed connection sends
the retry all the same, so the job asks again and never waits for ever. A job
that is cancelled cancels the connection.

A question a job can ask for each item has a checkbox that gives the same
answer for every later case of the same kind. A name the destination cannot
hold is asked about with **Rename** (the proposal can be edited; Enter after an
edit) and **Skip** (the default), and "Do this for all names that are
refused". Tests: `tools/test-in-container.sh --ignored --filter name_question`.

A. Question. A heading (sentence case, a question or a statement of what
happens: "Delete 3 items permanently?"), a message with what is affected, and
few answers: three at best and never more than four, on one row also with long
translations. Variants of one action go into a drop-down, and one button, named
after the choice, carries it out; a field that only one choice needs is active
only with it. Extra content (a file comparison, a name field, a drop-down, a
checkbox such as "Apply to all") goes between the message and the answers.
- Answers form one horizontal row at the bottom, right-aligned. The leading
  answer is the one that backs out (Cancel, Abort, Skip), the last the
  preferred one. Only when the dialog is squeezed (a phone-sized window, a
  large text scale) the answers wrap to further rows; the dialog is always as
  high as its content.
- Tab goes round the question. Text that is selectable only with the mouse (the
  message, the paths of the overwrite conflict) has `can-focus` off, not only
  `focusable`: a selectable label otherwise claims a focus it cannot take, and
  Tab stops there. A file row of the conflict is one Tab stop; its tooltip is
  the path and Ctrl+C on it copies the path.
- Labels are verbs and at most three words ("Move to trash", "Overwrite if
  newer"); no "OK"/"Yes"/"No".
- Enter gives the default answer: the safe one (Cancel, Skip, Keep) for
  destructive questions, the suggested one otherwise; a positive default has the
  `suggested-action` style, and the default answer always holds the focus. A destructive answer has `destructive-action` and
  is never the default unless the whole question is about it ("Delete 1 item
  permanently?" after the user chose "Delete").
- Escape and the window's close give the close response (Cancel, Abort); it is
  always set.
- A long message wraps (names and paths may break anywhere); lists of names are
  cut to eight lines. Paths inside file comparisons are selectable and wrap.
  The message never scrolls: put detail that can be long in a list inside the
  extra content (see Type B) or a details expander.
- A question with more than a message and a checkbox (the overwrite conflict)
  shows its details as a boxed list of two-line rows (role, then path and file
  information), not as running text.

B. Form. A heading line (`title-3`, left-aligned) when the title is not in a
header bar, labelled fields, an inline error line (`error` style label under the
field, never a second dialog), and a button row at the bottom made with
`dialog_defaults::button_row()`: right-aligned, Cancel first, the action last in
`suggested-action` style, named after the action ("Copy", "Pack", "Create"), not
"OK". Optional extra buttons (Queue in Copy) sit between them.
- Enter in any entry, spin button or checkbox activates the default action
  (`set_dialog_default`); Escape closes the dialog (`adw::Dialog` does this).
  The action button is insensitive while the input is invalid.
- Forms with pages or many rows (Properties, the saved-location editor, the
  font chooser) may use a header bar with Cancel at the left and the action at
  the right instead of a bottom row (HIG "dialogs with a header bar"), never
  both. Preferences and the About window have a plain Close.
- Long values (paths, URIs) in entries scroll; in labels they ellipsize in the
  middle with the full text in the tooltip, or wrap when they are the point of
  the message. Details that most users do not need go into an `AdwExpanderRow`
  or a revealer ("More options"), closed by default.
- Initial focus is on the first field (the answer field of a question the user
  must type into, not its default button), and the dialog gives the keys back to
  where they were when it closes: the panel, or the widget of the tool page it
  was opened from (`window/tests/dialog_focus_tests.rs`). The window does this
  for every dialog (`window/commands.rs`): over a tool page the focus goes back
  to the widget that had it, or to another one of the page when that is gone,
  never to a panel behind the page. A tool needs no code for it. A focus that
  comes back to a panel's list, from a dialog or a tool page, is on the cursor
  row, also when the folder was read again in the meantime (GTK alone would
  take the first row).
- Every form without a header bar has the heading, password and certificate
  prompts too (only questions use `title-2`). A field's caption is left-aligned
  above it and is its mnemonic widget; a compact grid (Pack) may put captions at
  the left. One to four values are labelled entries and checkboxes; a list of
  independent options is a boxed list of `adw` rows.
- Every form has a Cancel button, except one that only shows a result: its
  Close has no `suggested-action`.

C. Progress. One window per job, not blocking: the status line and the current
item ellipsize in the middle (`PROGRESS_LABEL_CHARS`), buttons at the bottom
(Pause/Resume, Background, Cancel), closing it sends the job to the background,
it never changes size while the text changes. A question of the job (type A) appears over
the main window and brings the progress window back when it is answered.

D. Tool window. Resizable windows with a header bar; they remember their size
and position, hold their own toolbar and status area, and close with Escape or
Ctrl+W unless a text field uses the key. Tool windows never ask questions in
their own layout: they open a Type A question over themselves.

E/F. Notices are toasts (`window.notify`) unless the user must decide
something, which is a Type A question; the dialog is not used to say "done".
A toast is shown where the user is looking: over the Preferences dialog, over
the page that covers the panels, else over the panels. One with a button, or one
that stays until it is closed, moves along when that page or dialog closes
first, and a button that shows something in the panels ("Show") closes them.

Accessibility applies to every type: controls have accessible names
(`a11y::name_controls` runs for every form and question), the focus is visible,
and everything is reachable with the keyboard. All strings are translatable,
sentence case.

### Look and feel in every window

- Width: every dialog and page is usable in a window 360 px wide. No fixed size
  request or minimum list width above that; rows of buttons wrap
  (`button_row()`, `adw::WrapBox`), long text ellipsizes or wraps. This holds
  in every language, and for hidden pages of a stack too: their minimum width
  widens the visible page. A window or `Adw.BreakpointBin` with breakpoints
  does not report such an overflow, it cuts the right edge off.
- Spacing: margins of dialogs come from `.dialog-content`; popovers use 6 px,
  with 6 px between related controls and 12 px between groups.
- Tool pages: the fields at the top, a separator, the result list, a footer with
  status at the left and actions at the right, the main action last and
  `suggested-action`. The default widget is the main action that changes
  nothing by itself (Search, Compare); one that changes files without a further
  question (Rename of Multi-rename) is not, so that Enter in a field cannot run
  it. No Close button on a page (the back button and Esc close it).
- Option popovers and chips: options that are not needed every time are in a
  popover behind a labelled menu button ("_Options", "_Filters"); what is set
  there and changes the result shows as removable chips next to it.
- Lists and columns: boxed lists or a column view with column titles; paths
  ellipsize in the middle with the full path in the tooltip.
- Empty, loading and error states: an `adw::StatusPage` in place of the content
  (icon, title, one sentence, at most one or two actions), a spinner while
  loading. An empty list is never a blank area or a focusable row.
- Status and progress: one status line, ellipsized; a progress bar when the total
  is known, else a spinner; Stop next to what it stops.
- Icons and tooltips: symbolic icons, never text glyphs such as arrows for an
  icon; every icon button has a tooltip (with the shortcut, if it has one) and an
  accessible name.
- Choices: a drop-down row of a form shows the chosen value in full
  (`show_whole_choice`); title and subtitle wrap instead.
- Wording: sentence case for titles, buttons and labels; "…" (one character) on
  a command that asks for more before it acts, and in placeholders and progress.
  A directory is a "folder".
- Mnemonics: tool pages give their main buttons and menu buttons one; dialogs
  only where a key saves several Tab presses.
- Tab follows the visual order; a scroller or label is never a stop of its own.
- Context menus: `PopoverMenu` from a menu model, with the commands' own labels,
  no icons; Menu and Shift+F10 open it on the focused row.
- Light and dark: named Adwaita colours only.

Checking: `window/tests/dialog_layout_tests.rs` asserts that the overwrite question is as wide
as the Copy form and that its answers are in one row at the bottom. For
screenshots (light and dark) of the Copy form, the conflict, delete and error
questions run `LCMD_SHOT_DIR=DIR tools/test-in-container.sh --ignored --filter
dialog_layout` and `... --filter question_screenshots`. The same file opens every
form (table `FORMS`; a new form gets a row) in a window 360 px wide and checks
that nothing is cut off and that it does not start on a button
(`--filter forms_`, with screenshots when `LCMD_SHOT_DIR` is set). It also
opens every tool page at 360 px in every language of `po/LINGUAS`, with three
window buttons (`--filter in_every_language`, also with screenshots; of
Preferences only the list of pages).

## Plugins (Preferences > Plugins)

`settings/plugins_page.rs`. A group with what plugins are and two rows, **Open plugin
folder** (creates it and shows it in the active panel; the preferences close) and **Look
for plugins again**. Below, one expander row for each plugin found: its name, its state
(on, off, or why it cannot be used) and a switch; expanded, the description, version,
author, what it adds, the folder, the last error and output, and **Try again** after
repeated crashes. With none found the list says so. Manifest texts are never markup.
Turning on a plugin that has not been trusted asks first (`plugin-trust-question`,
Cancel is the default and Esc). A trusted plugin's row has **Forget trust**: the plugin
stops, is off and asks again when turned on; the focus moves to the switch. The page has no
"Reset to defaults". **Remove saved settings…** (insensitive when nothing is saved) lists the
plugins something is saved for, installed or not, each with a button that asks
(`plugin-remove-saved-question`, Cancel is the default) and removes its settings, passwords
and last answers. Opening the page starts
no plugin. A panel inside an archive of a plugin that is turned off goes to the folder of
the archive, one in a place of it back to where it was (or home), with one notice per
window.

**The settings of a plugin** (`settings/plugin_settings_page.rs`, `plugin-settings`). A
plugin with `[settings]` has **Settings…** in its row, also when it is off; the search of
Preferences finds the row by it and by the labels of the settings. It opens a dialog over
Preferences with the fields, under "Plugin “name”"; nothing is started. A change counts at
once: a switch or choice when changed, a text or number after a short pause, on Enter, on
leaving the field and on closing. A value that does not fit is said at the field and not
saved. Defaults are not written. **Reset to defaults** removes the saved settings, not the
passwords, with Undo in a toast. A password is saved on Enter, on leaving the field or on
closing; under it stands whether one is saved, with **Remove password**, or that "Save
passwords of network locations" forbids it. Two windows show the same.

**Places** (`plugins/places.rs`, `plugins/form.rs`). The file systems of plugins that are
on follow the other protocols in the form of a network location; the rows come from the
manifest, their texts are never markup. Text, number, switch, list and password fields are
the rows of the rest of the form; fields with help and the other kinds look as in the form
of a command (below). `show_if` hides fields, which keep what was typed while the form is
open. The one choice "Ask every time / Remember password" stands before the first password
and counts for all of them; under each password it says which plugin it is sent to. A
saved password's field says that empty keeps it. When a connection failed and the plugin
named a field, Edit marks that field and shows the message, until the field is changed. A
saved place whose plugin cannot be used says why and only its name can be changed. Opening connects first, so declining leaves the
panel where it was: `plugin-password-question` (with "Remember password") and
`plugin-choice-question` (Cancel is the default) name the plugin. A listing that needs a
password, as after a restart, shows the error with Retry. When a listing fails
because of a plugin, the error page ends with the last line of the plugin's error
output (plain text, control characters removed, at most 500 characters). A place is shown as
`name:/folder` (the path bar also reads it); Copy path keeps the URI.

**The form of a command** (`plugins/form_dialog.rs`, `plugin-form`). The title is the
command's name, under it "Plugin “name”" and the plugin's text, so it cannot pass for a
question of lcmd; all texts of the plugin are plain text, never markup. The footer has
Cancel and one button named by the plugin ("Continue" without a name). The fields are rows
of a list, one list for each group, an advanced group folded in an expander row:

- *Controls*: an entry; for a file or folder with a browse button that opens the system's
  chooser; a box of several lines; for a date an entry ("Year-month-day") with a calendar
  button; for suggestions a history entry whose list also opens on typing; a number entry; a
  drop-down (searchable from 9 entries); for several choices a scrolling list of check boxes
  with a search from 9 entries; a switch; a password entry. Under it the help and, for a
  password, "Sent to the plugin “name”.".
- *While typing*, `show_if` hides and shows rows and `default_when` changes a field only
  as long as it has not been changed by hand. A list with no visible row is hidden.
- *Keys*: Tab goes through the fields in order (also out of a box of several lines), every
  label has a mnemonic if the plugin gives one, the list of choices is one Tab stop with
  arrows and Space. Enter accepts the form when it is valid, except in a box of several
  lines. Cancel, Escape and closing the window cancel.
- *Focus*: the first field with an error, else the first empty one, else the first.
- *Errors*, from the plugin or from the check of the protocol's rules, stand under their
  field, which is marked invalid; they are the field's description and error message and are
  announced. A group with an error opens. What was typed stays when the form comes back.
- The dialog also closes when the job is cancelled or the plugin ends; a second form for the
  same window waits for the first. Passwords are cleared as it closes and are not among the
  remembered answers.

GUI tests: `plugins/tests/plugins_tests.rs` (`--filter plugins_tests`),
`plugins/tests/places_tests.rs` (`--filter plugins::gui_tests::places_tests`) and
`plugins/tests/forms_tests.rs` (`--filter forms_tests`, with `settings_page_tests.rs` and, for
places, `connection_form_tests.rs`); with `LCMD_SHOT_DIR` they save
light, dark and 360 px screenshots.

## RAR archives (read-only)

Enter (or Right in the Full view; Left leaves) on a `.rar` opens it like any archive folder (rows with size, date and the
`R` attribute; `..` leaves it). F3 on a member shows the bounded preview, F5
copies members or folders to the other panel, and Unpack unpacks the archive
or the selected members. F8, F7, F6, F2 and F5 into a RAR are insensitive in the menus and
buttons, and their shortcuts show the toast "RAR archives are read-only" and
change nothing. Without 7-Zip or unrar the
panel shows "RAR support needs unrar or 7-Zip installed"; encrypted members ask
for the password (see "Archive password dialog"; with only unrar they say that
7-Zip is needed). Check:
`LCMD_RAR_SMOKE_SCREENSHOT=/tmp/rar.png python3 crates/lcmd-app/tests/rar_smoke_x11.py`
(under Xvfb, with 7z or unrar installed) opens the committed fixture, enters
`docs`, previews and copies `guide.txt` and verifies that F8/F7/F6 leave the
archive byte-identical.

`.7z` archives open the same way through 7-Zip (`7zz`, `7z` or `7za`); without
it the panel shows "7z browsing needs 7-Zip installed". GUI test:
`tools/test-in-container.sh --ignored --filter seven_zip_archives_open_with_enter`
packs a small archive, opens it with Enter and walks its nested folders.

## Opening a file from an archive

Enter on a member (`archives/archive_open.rs`, rules in
`lcmd-core/src/platform/open_safety.rs`, [guide](guide/archives.md#opening-files-from-archives)):
a name that is a program asks first; a name of a safe type unpacks at once; any
other asks first while `archives.confirm_open` is on. A file unpacked without a
question is then checked: a safe type whose content agrees opens with the toast
"Opened a copy. Changes are not saved back to the archive."; program content, or
(with the setting on) content that does not agree, asks "Open “name”?" then, and
Cancel removes the copy. A question about a program has no "Do not ask again";
it and every question after unpacking have Cancel as the default. A copy from a
plugin's place never opens unasked because of its type. The copy loses every
execute permission. GUI tests: `archives/tests/archive_open_tests.rs`.

## Archive password dialog

Opening an archive whose names are encrypted, and F3, F5, Unpack or Test of an
encrypted member, show an `adw::Dialog` titled "Password required" (module
`archives/archive_password.rs`): a heading, a body naming the archive ("“name.zip” is
encrypted. Enter its password to open it."), a `gtk::PasswordEntry` with the
peek icon, a hidden "Wrong password" label (`error` style), a "Checking the
password…" row with a spinner, and Cancel / Unlock (suggested, the default:
Enter in the entry unlocks; insensitive while the entry is empty; jobs that may leave an encrypted volume out of a disk image add "Skip this volume", `JobQuestion::VolumePassword`). Unlock
checks the password on a worker thread (`ArchiveVfs::check_password`); a wrong
one clears the entry, shows "Wrong password" (for 7z, RAR and ZIP, by the name
of the file: "Wrong password, or the archive is damaged", `PasswordError::refused`)
and keeps the dialog. Cancel,
Escape or closing it stops the operation: the viewer is not opened, a job is
cancelled, and a panel that was listing the archive goes back (its history,
else the folder holding the archive). Jobs ask through
`JobQuestion::Password`, the panel through `Effect::AskArchivePassword`.
"Forget archive passwords" (Files menu, palette) clears the passwords kept in
memory and shows the toast "Archive passwords forgotten". GUI tests:
`tools/test-in-container.sh --ignored --filter archive_password` (F3 on an AES
zip member: wrong, then right with Enter, the second member without asking,
Forget, Cancel; and a 7z with encrypted names: Cancel goes back, wrong then
right lists it). Screenshots: `--scenario archive-password` and
`archive-password-wrong` with `--screenshot FILE`.

ISO disc images (`.iso`, and `.img` files with the ISO 9660 signature) open the
same way with the built-in reader; the space line below the listing shows
"Volume label: {label}" instead of the free space, F8, F7, F6, F2 and F5 into
the image are refused with "Disc images are read-only" (or the generic archive
reasons), and Rock Ridge links are listed but not copied by F5. GUI test:
`tools/test-in-container.sh --ignored --filter iso_images_open_like_folders`
opens an image with Enter, checks the label and the refused commands, enters a
folder and copies a file out with F5.

Floppy disk images (`.img`, `.ima`, `.flp`, `.vfd`, `.dsk` with a FAT boot
sector) open the same way; the space line shows the volume label and the free
space. They can be changed like folders (F5, F6, F7, Shift+F4, F2, F8; deleting
is permanent); an image that is read-only, inside another archive or needs
checking refuses the commands with the reason. GUI tests:
`tools/test-in-container.sh --ignored --filter floppy_images_open_like_folders`
opens an image with Enter, checks the label, enters a folder with a long name
and copies a fragmented file out with F5; `--filter writable_floppy_images`
copies in, creates, renames and deletes.

Virtual disk images (`.vhd`, `.vdi`, `.qcow2`, and `.img`/`.raw` disks with a
partition table) open the same way; the root lists the partitions as folders, and
entering a partition whose file system cannot be read shows the reason.
GUI test: `tools/test-in-container.sh --ignored --filter vhd_images_open_like_folders`
opens a dynamic VHD with Enter, checks the partition folders and the refused
commands there, enters the (writable) FAT partition and a folder in it and copies a fragmented
file out with F5; `--filter qcow2_images_open_like_folders` opens a QCOW2 image
the same way (and likewise `vhdx_`, `vmdk_`, `ext4_partitions_`,
`exfat_images_`, `btrfs_partitions_`, `bare_btrfs_images_` and
`ntfs_partitions_open_like_folders`). AppImages (Enter starts one, Ctrl+Page Down
opens it) and Snap packages: `--filter self_extracting`. FAT and exFAT partitions of raw, VHD,
VDI, VHDX, sparse VMDK and QCOW2 images take F5, F7, F2 and F8 like a floppy
image (`--filter fat_partitions_of_qcow2_images_take`,
`--filter fat_partitions_of_dynamic_vhds_take`,
`--filter fat_partitions_of_vhdx_images_take` and
`--filter exfat_images_take`); the partition list, streamOptimized and split
VMDK images and other file systems refuse them with the reason.

Encrypted partitions (LUKS, BitLocker) and encrypted QCOW2 and VDI images ask
for their password with the archive password dialog when entered (it names the
partition and the image; BitLocker mentions the recovery key; a suspended
BitLocker volume opens without asking), then browse read-only. GUI tests:
`--filter luks_partitions_ask`, `--filter encrypted_qcow2_images_ask`,
`--filter bitlocker_partitions_ask`, `--filter suspended_bitlocker` and
`--filter encrypted_vdi_images_ask`.

While a listing shows nothing yet and has run for more than 300 ms, the panel
shows a loading page instead of the empty list: see "Slow reads" below. For a
disk image, a partition or an archive its title says so ("Reading disk image…",
"Reading partition…", "Reading archive…") and, once the indexer has found
entries, "N items found" is added (the indexer counts them in the `CancelToken`
of the read, the window polls it four times a second; a file system scan counts
its entries as it finds them, so the number grows during the slow part).
Escape cancels (`escape_cancels_the_scan_of_a_slow_partition`), and an empty
folder that was read shows the normal empty list.

A partition that cannot be browsed (an unsupported or damaged file system, an
unknown one, an encrypted one, swap) and a disk image the container refuses
show a detail page in the panel instead of the plain error page
(`panel/diagnosis_page.rs`, template `diagnosis_page` in `ui/panel.blp`; the
core describes the case as a `VolumeDiagnosis`, `lcmd-formats/src/archive/vdisk/diagnosis.rs`,
carried by `VfsError::InvalidArchive { diagnosis }`, `Msg::ListingFailed` and
`LoadState::Failed`). A compact status page: the title names the cause ("ext4
features not supported", "F2FS is not supported yet", "Damaged NTFS volume",
"Unknown file system", "Encrypted disk image"), the description is the reader's
own message, then groups of selectable rows (widget names `diagnosis-<row>`):
the blocking items with raw values (named as the format's specification
names them, never translated), "Volume" (file system, reader, signatures found
with their offsets, the superblock or boot sector fields; for an unknown volume
the first bytes and the signatures looked for), "Partition" and "Disk image".
"Copy details" copies a plain-text English report (also tooltip text); "Retry"
is shown only when the failure can change (a read error). Esc, Backspace and
Left leave the partition as usual. The quick view's Metadata mode of the image
lists the same facts in a "Partitions that cannot be opened" group and as
"Cause" and item rows of a refused image. GUI tests:
`tools/test-in-container.sh --ignored --filter partitions_that_cannot` (ext4
with `dirdata`, F2FS, unknown bytes; Copy details; Backspace and Left) and
`--filter images_that_cannot_be_opened`; `LCMD_DETAILS_SHOTS=DIR` makes the
first write light and dark screenshots of the page.

## Tools in the main window

The viewer, the search, Preferences, Multi-rename and Synchronize folders
open as pages over the panels of the main window (`window/inline_host.rs`; the
content stack gets one page per tool, named by its id: `viewer`, `search`,
`preferences`, `multi-rename`, `sync`, `compare-files`). Preferences > Windows > Tool windows
has one choice per tool, "Inside the main window" (default) or "In a separate
window" (`viewer.open_in`, `search.open_in`, `tool_windows.preferences`,
`tool_windows.multi_rename`, `tool_windows.sync`); a change applies the next
time the tool opens. Preferences as "In a separate window" is not a top-level
window but an `AdwDialog` over the main window, as GNOME's preferences are.
F-key operation dialogs, confirmations and other small
dialogs always stay dialogs.

While a page is open the header bar shows a flat back button at its start
(icon and a label naming where it goes: "Panels", or the page underneath, such
as "Search" for a viewer opened from the search; tooltip "Back to panels
(Esc)") and the tool name as the centred title. Esc and Alt+Left go back too
(Alt+Left not in Synchronize folders, where it deletes on the left side;
Esc there first leaves the side-by-side compare view). In the narrow layout
of the window (below 800 sp wide) the back button is
only its icon; the tooltip and accessible name still say where it goes. The main menu is
disabled, panel shortcuts and the command palette are inert, and the focus
returns to the panel row it came from. A tool is open at most once: invoking
it again focuses it. Synchronize folders asks "Save changes?" before going
back with unsaved edits in its compare view. In a very low window (the minimum
is 294 px) the content of Search, Multi-rename and Synchronize folders scrolls,
so that the row of buttons below it stays in sight. GUI tests:
`tools/test-in-container.sh --ignored --filter inline_tool` (and `viewer_over_the_search`).

## Multi-rename

Rename and Undo are jobs (`operations/multi_rename_jobs.rs`). While one runs, the
tool is paused ("Renaming…", "Undoing the rename…"), a second one is refused, and
after a second the progress window with Cancel appears; closing the tool leaves
the job running, and quitting asks as about any job. After Cancel the rows and the
banner say what is renamed ("Renamed 3 of 10 items."); Undo goes back to editing.
The preview is built on a worker thread; a short list waits for it for up to
100 ms, so that it does not flicker.

Ctrl+M (File operations > Multi-rename) opens the tool for the marked items,
or the item under the cursor, as the `multi-rename` page of the main window or,
with Preferences > Windows > Tool windows, in a window of its own (Esc closes
it there; on the page Esc and Alt+Left go back as for every tool). It is built
from `ui/multi_rename.blp` and `tools/multi_rename.rs`; the engine is described in
[MULTI_RENAME.md](MULTI_RENAME.md).

The window is a sibling of the search window: the preview is the main area, a
compact bar above it holds the rules and a bar below it says what will happen.

- **Fields.** Name mask and extension mask (each with a "+" button that opens a
  menu of placeholders: name and extension ranges, `[P]`, `[G]`, counters, date
  and time, photo, music and video, case modifiers, `[=…]` expressions and literal brackets; it inserts
  at the cursor and puts the cursor inside `[=…]`), then search for (with the
  "Regular expression" `.*` and "Case sensitive" `Aa` toggles) and replace with.
  An empty extension mask keeps the extension. In a narrow window the four
  fields are under each other.
- **Presets, counter, options, steps.** Under the fields: the "Presets" menu (it
  lists `<Default>` and the saved presets, with "Save as preset…" and "Delete
  preset…"; the button names the loaded preset), the "Counter: 001, 002…"
  button (its popover has start, step and digits), "Options" (only first,
  replace the whole name, include the extension, case of the name, drop the
  original extension), and "Add step" (its arrow: "Duplicate this step"). An
  option that is not at its default shows as a chip with a remove button.
  The "Steps" and "Script" switcher is at the end. Saving a preset: an existing
  name is replaced; steps that are switched off are not saved; a script that is
  the selected saved script is saved by reference. Presets and scripts are
  written to `[[rename.presets]]` and `[[rename.scripts]]` in the config file. A
  new installation starts with eight `Sample: ...` scripts in "Saved script"
  (see [SCRIPTING.md](SCRIPTING.md#samples)) and two `Sample: ...` presets for
  photos and music; they are added only when the
  config file is created and can be deleted.
- **Step list.** With two steps or more a list appears above the buttons: the
  steps in the order they run, each with a check box that switches it off and a
  summary of its masks, and buttons to duplicate, move up, move down and
  remove the selected step. The fields show the selected step.
- **Script page.** A monospace editor with the contract as help text and the
  saved scripts. A script that does not compile is reported under the editor
  with its line and column and marks the page; a script that fails for one item
  marks that item. The divider under the editor is remembered as a fraction of
  the height (session file, `[multi_rename] split_ratio`, 0.1 to 0.9), so it
  fits other window sizes (`tools/multi_rename_split.rs`); on the Steps page the
  fields take their natural height.
- **Preview.** A column view (`tools/multi_rename_preview.rs`): icon and old
  name, new name (relative, `2024/photo.jpg` when the item moves into a
  subfolder) with the changed part bold and underlined, and status (an icon and
  the reason for a problem). Unchanged rows are dimmed. It is rebuilt about
  120 ms after the last edit; above 2000 items on a worker thread, and until
  that preview is on screen Rename (and Ctrl+Enter) does nothing, so nothing is
  renamed by earlier rules or an earlier order. "All items /
  Changes / Problems" chooses what is listed. "Order" (and the header of "Old
  name") sorts by name, extension, date or size; the toggle reverses; the arrow
  buttons or Alt+Up / Alt+Down move the selected item (not in a filtered list).
  The counter follows this order.
- **Photo, music and video details.** When the rules use `media`, the files are
  read on a worker thread (`lcmd_core::rename::read_media_batch`, cached per
  location, size and modification time while the tool is open). The status says
  "Reading file details: 120 of 2000…", there is no plan and Rename does
  nothing until all are read. A file without a value it needs gets a warning
  icon and the reason as its status, keeps its name and is listed under
  "Problems"; it does not disable Rename.
- **Errors.** A mask, search or script error is shown under its field, on the
  step row and above the item list, and every item shows it as its status.
  Rename stays disabled while any item has a problem or nothing would change.
  Items that cannot be renamed (not in a local folder, read-only mount, name
  rules, collisions, moves out of the folder) show the engine's reason.
- **Keyboard.** The focus starts in the name mask. Enter in a field goes on to
  the next one (name, extension, search, replace, list) and never renames;
  Ctrl+Enter renames. Down in a field goes to the list. In the list F3 views
  (only when the tool is a page of the main window) and F4 edits the item, and
  Shift+F10, the Menu key or the right button open its menu (View, Edit, Move
  up, Move down). Esc closes a completion list or a popover, then shows all
  items again, then leaves. Every key is a command that can be rebound
  (Keyboard shortcuts, "Multi-rename"; they act only in this tool):

  | Key | Command |
  |---|---|
  | Ctrl+Enter | Rename |
  | Alt+N, Alt+X, Alt+S, Alt+W, Alt+I | name mask, extension mask, search, replace, the items |
  | Alt+P, Alt+U, Alt+O, Alt+F | presets, counter, options, which items are listed |
  | Alt+C | Steps or Script page |
  | Alt+A, Alt+D, Alt+Delete | add, duplicate, remove a step |
  | Alt+Shift+Up / Down, Ctrl+Page Up / Down | move the step, choose a step |
  | Alt+Up / Down | move the item |
  | Alt+Z, Alt+R | undo the rename, show the result list |

- **Rename, results and undo.** Rename runs the plan through the rename log
  (everything is rolled back if a step fails), refreshes the panels and pauses
  editing, with a banner "Renamed n items" and its "Undo" button, and no
  dialog. "Results…" (and Alt+R) shows the result list in a dialog with "Copy
  the list". A failure is still a dialog. "Undo last" undoes the last batch (folders the batch created are
  removed when empty) and re-enables editing. After the tool is closed the
  command "Undo last multi-rename" (palette, main menu, optional shortcut)
  undoes the last batch and reports in a toast.

Dates in `[d]`, `[t]`, `[Y]`… and in scripts use the local time zone (`[d]` and
`[t]` the locale's date and time format).

GUI tests: `tools/test-in-container.sh --ignored --filter multi_rename`; the
screenshot and workflow check is the `multi-rename` self-test scenario.

The Script page and the `[=expression]` parts of the masks are Rhai editors with
syntax highlighting and code completion (`dialogs/script_editor.rs`; behaviour in
SCRIPTING.md, "Editor"). Ctrl+Space or a typed `.` opens a popover list under
the cursor while the focus stays in the editor; Escape closes the list first
and the page or window only when no list is open. GUI tests:
`script_editor_*` and `mask_expression_editor_*` in `tools/tests/multi_rename_tests.rs`.

Below the fields a warning says when a replacement names a group its search
does not have (`search_warning`; the step shown first, then other steps that
are on). Asked for with nothing to work on (the cursor on "..", an empty
folder), a notice says why the tool does not open.

## Names with control characters

A name with a line break, a tab or another control character is shown with a
visible mark (the control pictures of Unicode: `␊`, `␉`) in panels, tab titles,
the window title, the job list, the Multi-rename preview and the dialogs that
name items (delete, conflicts, properties), so that it cannot break a line.
`lcmd_core::shown_name` does it, for showing only: operations, the rename field
and copying names to the clipboard use the real name.

## Viewer (F3)

Preferences > Windows > Tool windows > "Open the viewer (F3)" (`viewer.open_in`) chooses where F3
opens the viewer; it applies the next time the viewer opens.

- `window_overlay` (default): the viewer fills the whole content area of the main
  window, below the header bar, as a page of a `gtk::Stack` (`content_stack`, pages
  `panels` and `viewer`). The whole area is covered, including the command line and
  function-key bar, because their keys are panel commands that are inert while the
  viewer is open. The header bar keeps the window controls, shows the file name
  (full path in its tooltip) and gets the labelled back button of the in-window
  host (see "Tools in the main window"); the toolbar is hidden and the main menu
  disabled. The window title is "Viewer — <path>" like the separate window
  and returns to "lcmd — <location>" on close. Panel shortcuts and
  type-to-search do not fire while it is open. Opening another file (F3 again, or
  Search "View") reuses the viewer page; `n`/`p` step through the listing
  (see "Next and previous file").
- `separate_window`: a separate transient window, as before.

Closing keys (both modes): Esc, F10 and Q; F3 too while the search box is empty (with
search text F3/Shift+F3 find next/previous). Esc priority: an open popover closes
first; Esc in a viewer entry clears the search text (search entry) or just leaves
the entry (offset and encoding entries), returning focus to the content; Esc anywhere
else closes the viewer. Closing cancels loading and drops the file, and an inline
viewer returns focus to the same row of the panel. Before this change Esc did nothing in
the separate window.

Toolbar: one slim row (same in both placements), whose controls wrap onto further
lines in a narrow window or quick view. On the left the flat
Text / Hex / Preview / Metadata toggles (tooltips show the 1 / 2 / 3 / 4 keys; Preview only for a file that has one),
followed by up to three views of viewer plugins (keys 5 / 6 / 7, named by the plugin, tooltip with its name); for a picture the
linked zoom out / fit / zoom in / rotate icon buttons follow it. On the right a search
toggle (Ctrl+F) and a "more" menu button (Ctrl+G) whose popover holds "Go to offset"
(decimal or 0x…, Enter or Go) and an Encoding dropdown (Auto-detect, UTF-8, UTF-16,
Windows/ISO/KOI8/CJK code pages; choosing one reloads the file as text). Ctrl+F reveals
a search row (a `gtk::SearchBar`) with the entry and Previous/Next icon buttons; it is
folded away again by the second Esc. F3 / Shift+F3 (in the search field also
Enter / Shift+Enter) find next/previous (text or hex
bytes depending on the mode). A search goes round the file: past the last match it
goes on from the top, backwards past the first one from the end, and the status
line (and a screen reader) say "Search continued from the top" or "from the
end"; "No match found" means the whole file has none. Search and the menu are hidden for a picture and in metadata mode (and while the page says why there is no
image). Status
information (path, line count or hex offset, search results) is in the bottom line.

Selecting and copying (`viewer_widget/selection.rs`, `lcmd_core::viewer::selection`): the
selection is two positions in the document (a line, block or row and a byte offset in its
text), not in the widgets; "all" is the full range. It is drawn over the content from the
labels in view, each of which names its place, so rows loaded later show it too, and it is
copied by reading the file or the document: the file on a worker thread (cancelled when the
view or file changes), decoded in the view's encoding, without BOM, with `\n` line breaks,
no line numbers, long lines complete. Ctrl+A selects all and Ctrl+C / Ctrl+Insert copies,
in every mode with text, also in the Quick View with the focus. Limits: 64 MiB of selected
text, 16 MiB of a file as hex dump; beyond them the status line says why nothing was
copied, and a view that holds only a part of a file says so after copying all of it. A
click in the content, a mode or file change clears the selection; Esc closes the viewer as
before (in the Quick View it also clears). Right click (not on a link, which keeps GTK's
menu), Menu and Shift+F10 open a menu with Copy and Select all. In entries the keys act on
the entry.

A part is selected by the mouse or Shift with the keys (`viewer_widget/select_input.rs`):
positions are found from the lines of the labels in view (rows of the hex view). A drag
goes on across rows and scrolls at or beyond the edges (a timer that runs only then);
Shift+click, double click (word) and triple click (line) work too. A press on the text is
claimed, so the labels' own selection does not start; links, buttons (copy a code block),
scrollbars and fingers are left alone. Shift+arrows, Page Up/Down, Home/End (Ctrl+Shift:
words, start and end of the file) move the end from the last click, or from the top line
in view; rows that are not there are scrolled to first, and the line reached is announced
to screen readers. A selection made so is also the primary selection (middle click paste)
up to 1 MiB. Tests: `tools/test-in-container.sh --ignored --filter select_` and
`--filter copy_`.

Metadata mode (key 4, also in quick view): a scrollable column of groups (`viewer/metadata_view.rs`,
shared with the Details page of the properties editor): "File" (name, location, type, MIME
type, size in the configured size format and as exact bytes, modified/created/accessed in
the configured date format, permissions) followed by the groups the core extracts from the
content (image, audio, video, executable, ...). It is read on a worker thread (a spinner row
while loading, a one-line message on errors) and its values are selectable. Up/Down,
PgUp/PgDn and Home/End scroll it. The viewer opens in the mode of today (text, hex for
binary files, image); the quick view opens binary files in Metadata instead of hex, so
media files, executables and other unknown types show what they are. The quick view of a
folder is its metadata too: "File", "Contents" (items, files, folders and total size, computed
in the background with a spinner until done) and "File system" (type, free space); a folder
inside an archive or disk image shows "File", "Attributes" and "Contents" (counted through the
archive's VFS), other non-local folders the "File" group only. Sizes follow `general.size_units` and the quick view
re-renders when it changes (so does an inline viewer in Metadata mode). The status line says "Metadata" in this mode. See "Views remembered per file type" for the mode of the next file.

### Screen readers

The content of the viewer is a scrolled list of lines (or a text view without a
caret, in hex) that the viewer's keys scroll, which a screen reader does not
follow by itself. The viewer therefore announces lines
(`viewer_widget/speech.rs`), through the window:

- a file that opens in the full viewer: "a.txt: first shown line" ("empty file"
  for an empty one); Quick View announces nothing on its own;
- Up and Down: the line now at the top (in hex "0x10: bytes and characters");
  Page Up/Down, Home and End: the same with the line number ("Line 40: …");
- where a key cannot scroll (a file that fits, the last page), Down and Page
  Down go through the lines shown without moving anything, so that every line
  can be heard; Up and Page Up go back through them while the view cannot move
  that way either. At the last (or first) line nothing is said;
- a search: the line of the match (after "Search continued from the top" or
  "from the end" when it went round the file), else "No match found" and the
  like;
- another view (Text, Hex, Formatted), another encoding or Go to: the line shown
  first, with its number.

Keys held or pressed in quick succession are answered once, when they pause for
a quarter of a second and the lines are loaded. An empty line is "Blank", a row
is cut after 500 characters. Pictures, the rendered preview, the metadata and
plugin views that are not text are not announced, and neither is scrolling with
the mouse or sideways. Nothing is announced on Windows (GTK has no screen reader
support there).

### Views remembered per file type

`viewer.remember_view` (on by default) makes a mode the user picks (mode button,
keys 1 to 4, "Toggle formatted view"; `pick_mode` in `viewer_widget/modes.rs`)
the mode of later files with the same extension (`lcmd_core::view_key`: lower
case, `tar.gz` and the like as one, none without an extension). The viewer and
Quick View have a list each, at most 200 entries, in `[view_memory]` of
`state.toml`. Modes lcmd switches to itself (content, a picture that cannot be
shown, Go to offset, a search from a rendered document, a lost Formatted view, full screen) are not recorded. The stored value of Preview is `preview`; `image` of older files means the same. Picking
the mode the file opens with removes the entry. The choice is applied before the
first content shows; where the file cannot show it (Preview for a file without one,
Formatted without a formatter or above the
syntax size limit, the text or bytes of a certificate or key in Quick
View) the normal mode is used and the entry kept. Without an extension, or with
the setting off, a viewer stepping to the next file keeps a Hex, Metadata,
Formatted or document Preview mode. A choice is written about a second later; that an entry
was used only reorders the list, saved with the next change or at quit.
"Forget all" in Preferences empties both lists.
Files inside archives, disk images and other VFS places are shown by the same `ViewerWidget` as local
files, in F3 and in the quick view: text with syntax colours, Formatted, Hex, Preview and Metadata, encoding
and syntax choice, search, Go to offset. `viewer/member_load.rs` reads the file through the registry's VFS on
a worker thread (same cancel token, password and EFS certificate questions with a retry, and the verifying
read to the end of an encrypted member as before) into a `SpooledFile` (`lcmd-core`, `tools/viewer.rs`): a
`lcmd-member-*` file in the user's temporary folder, created exclusively with owner-only permissions and a
random name, holding at most `archives.max_preview_bytes` bytes, removed when the viewer is dropped or
cancelled (it shows another file, closes, or the quick view moves on). While it is read the viewer's place
shows a "Loading…" line with the previous/next buttons; a failure or a question shows its text there.
Everything that depends on the name uses the member (`MemberSource`: location, entry, VFS), not the copy:
syntax detection, the CUE check, the status line (`archive.zip!dir/file.json`, with "(first 10 MiB only)"
when the file is cut at the limit), the window title and Metadata, which reads the member through its VFS
as before ("File" from the entry, "Attributes" with permissions, owner, link target and what the backend
reports: packed size, method, CRC, ..., and the groups extracted from the content within the extractor's
read budget (`MetadataLimits`)). In the quick view the viewer is built next to the current preview as for a
local file (the spinner and `READY_LIMIT` apply to the read too). A binary member opens in Metadata in the
quick view and in Hex in F3, as a local one does. Tests: `--ignored --filter quick_view_shows_metadata_of`,
`--filter colours_formats`, `viewer_colours_rust`, `viewer_says_when_a_member`, `quick_view_colours_a_member`,
`encrypted_zip_member`.
Disc and disk images get their own groups (`tools/metadata/disc.rs`, summaries from
`lcmd-formats/src/archive/summary.rs`; headers and tables only, bounded by a read budget, cancelled when the view
moves on): "Disc image" (ISO 9660 / UDF / CUE / raw BIN: format, features such as Rock Ridge,
Joliet and El Torito, volume label, identifiers, dates, file system size, CUE title and performer),
"Tracks" (one row per CD track: mode or Audio, length, title, file), "Disk image" (container
version or subformat, virtual size, size of the file, block size, compression, flags, partition
table, disk GUID), "Partitions" (one row per partition: name, file system, label, size, space in
use for FAT32, ext, Btrfs and XFS) and "Contents" (the first 20 entries of the root of a disc, and of a
bare FAT volume or floppy; partitions of a disk are not opened). An image that cannot be opened
shows its format, a "Cannot be opened" row with the reason, a "Cause" row and the blocking items
with their raw values; partitions that cannot be browsed (file system not supported, feature flags
the driver lacks, unknown, encrypted) get a "Partitions that cannot be opened" group with the
cause, the signatures found, the superblock fields and the items. The quick view opens `.cue` sheets in
Metadata mode (other text opens as text). Test: `tools/test-in-container.sh --ignored --filter
quick_view_describes`.
Certificates and keys (`tools/metadata/certificate/`; PEM, DER, PKCS#7, PKCS#12, requests, revocation
lists, private and public keys; at most 1 MiB read, 100 certificates) put their groups before "File": one
group per certificate ("Certificate", or "Certificate 1 of 3" with the leaf first and then its issuers),
with the note that only the validity dates are checked, whose rows start with "Status" (taken when the view
is built: "Valid" in the success colour with a check icon, "Valid, expires in N days" under 30 days and "Not
valid yet …" in the warning colour, "Expired on … (N days ago)" in the error colour; style classes
`value-good`/`value-warning`/`value-error` on the row, the text saying the same), "Common name",
"Alternative names" (the first five, "+N more"), "Issued by", "Self-signed", "Valid from"/"Valid until"
(the configured date format in UTC, marked "UTC"), then subject, serial, key, algorithms, CA, key usages,
fingerprints (monospace, class `monospace-value`) and version. Certificates past the tenth are one row each
in "More certificates"; requests, revocation lists and keys get their own groups ("Private key": type,
encrypted, format; never key material) and "Certificate file" ends the list (format, counts, PKCS#12
integrity and encryption). The quick view opens PEM text files (a BEGIN line at the start, or anywhere in a
file with a certificate extension) in Metadata mode; F3 opens them as text. Test: `--ignored --filter
certificates_show_status`.
Tests: `tools/test-in-container.sh --ignored --filter metadata`.

Image scale (preview of a picture, also in quick view): an image opens fitted to the view, so all of it
is visible with its aspect ratio kept; it follows resizing of the window or pane and is never
enlarged beyond 100% (a small image stays 1:1). Preferences > Windows "Show images in the
viewer" (`[viewer] image_scale` = `fit` (default) or `original`) chooses; "Original size" shows
the image 1:1 with scrollbars. The quick view follows the setting at once; a viewer applies it
the next time a file opens. The `F` key and the fit button (tooltip "Fit to window or original
size (F)") toggle fit / 1:1 in the viewer for the current file; zoom in/out switch fitting off.
The viewer's keys are fixed, so there is no command for it. The image is decoded once into one
texture; resizing only rescales it. Tests: `tools/test-in-container.sh --ignored --filter
fit` (`large_image_opens_fitted…`, `image_scale_setting_original…`, `quick_view_fits_a_large_image…`).

Image formats (`viewer/pictures.rs`): the content decides (`lcmd_core::image::recognise`, with the
name as a hint for SVG). WebP, AVIF, JPEG XL, BMP and ICO (with CUR) are decoded by lcmd, the
others by GTK and gdk-pixbuf; of an animation the first frame is shown, of an icon file the
largest picture and among those of one size the deepest.

- Every picture goes to GTK and gdk-pixbuf through `viewer/pictures/door.rs`: it always names the
  type (gdk-pixbuf's loaders for ICNS and QTIF guess the type of what is inside, so they are never
  used) and leaves the colour profiles out of a JPEG where gdk-pixbuf only stores them
  (CVE-2026-81893, `lcmd_core::image::jpeg`). Where gdk-pixbuf applies them, the file goes on
  unchanged. A test lists the other places in the sources that may decode a picture.
- An SVG drawing opens in the Preview mode and is rendered again, 150 ms after the last change of
  the scale, for the pixels it covers (at most 8192 on a side and 32 megapixels; beyond that it is
  scaled up). Text and Formatted show its source; the source of a compressed `.svgz` is shown only as bytes.
  A drawing that cannot be drawn opens as text, with the reason in the status line. The loader gets no
  address, so nothing the drawing refers to is loaded (`a_drawing_reads_no_file_and_no_address`).
- An image without a decoder (HEIC where the system has none) says so in place of the image: the
  format, that a decoder can be installed (on Linux, not in the AppImage and the Flatpak, whose
  loaders come with them), and that metadata and bytes can be viewed. The viewer stays in the Preview mode, so
  the other modes are one key away; Quick View shows the metadata with the sentence under it.
- Other images that cannot be decoded fall back to the bytes, as before.

GUI tests: `--filter picture_tests` (`LCMD_SHOT_DIR=DIR` saves screenshots).

Preview (key 3): what a file can be rendered as is `lcmd_core::viewer::preview::PreviewKind`
(picture or Markdown, by content and by the syntax in force, also one chosen in the Syntax list);
the button shows only then, and 3 on another file says "This file has no preview". A further kind
is a variant there and a renderer in `viewer_widget/preview.rs`, not a new button.

A Markdown document (`viewer/document_view.rs`) is parsed off the main thread by
`lcmd_core::viewer::markdown` (crate `pulldown-cmark`) into a flat, bounded list of blocks, and
drawn by a `gtk::ListView` that builds widgets for the rows in view only; long paragraphs and code
continue over several rows. Body text uses the interface font, a little larger and with a line
height of 1.5, code the viewer font, colours are Adwaita named colours. The margins around the
document follow the width of the view, from 8 to 24 pixels (`document_view/page.rs`). Headings of
level 1 and 2 have a line under them. Inline code has a tinted background, taken from the text
colour and renewed with the style. The pieces of a long code block are drawn as one box, with a
button at its top right that copies the whole block, shown while the pointer is over the block or
the focus is in its first piece. Links have the accent colour; they are underlined under the
pointer, and always in high contrast or when the accent is close to the text colour. Bare `http://`,
`https://` and `www.` addresses are links, found as GitHub finds them. Nothing is wider than the view: text, code and cells wrap, and a table row
(`document_view/columns.rs`) stacks its cells when the columns would get under five characters.
Headings have the accessible role heading; text is selectable per block or cell. Links are GTK
label links that lcmd follows itself: `#name` jumps, `http`, `https` and `mailto` open in the
default program, everything else is only shown; hidden and direction-changing characters of a
target are percent-encoded. Pictures are read only through `preview::read_picture` (a regular file
at or below the folder of a local document, after following links) and decoded to at most 2048
pixels a side. Search, Ctrl+F, Ctrl+G and F3 with a query switch to the Text view at the same place
(the preview has no search of its own). GUI tests: `--filter preview_tests`.

Wrapping (text mode, also in quick view): a "Wrap lines (W)" toggle right of the mode
group and the `W` key switch between scrolling long lines sideways (default) and
wrapping them to the window width. The choice is stored in `[viewer] wrap_lines` and
is also the Preferences > Windows switch "Wrap long lines in the viewer". Toggling
reloads the loaded window from the line that was on top. A wrapped logical line is one
line for line numbers, "go to line" and search. The viewer's keys are fixed (not
commands). Unwrapped, Left/Right scroll sideways (the range is the widest line laid
out so far, so it grows while scrolling; a line is cut at 64 KiB), and Shift+wheel or a
horizontal wheel scroll too (Shift+Home/Shift+End extend the selection; where there is no
text they jump to the start/end). Home/End keep
meaning first/last line. Wrapped, Left/Right do nothing. Tests:
`tools/test-in-container.sh --ignored --filter scrolls_sideways`.

Syntax colours (text mode, also in quick view): the text of known formats is coloured
by token: key = value files (INI, `.properties`, `.env`, `.gitconfig`, `.editorconfig`,
systemd units, `.desktop`, `.reg`), TOML, JSON, JSON with comments, JSON lines, YAML, diffs
and logs (web server access and error logs, IIS, syslog and `journalctl`, the kernel, auditd,
firewalls, mail servers, package managers, applications, containers, databases, Windows
servicing and installer logs, stack traces and JSON log lines: times, levels, processes and
components, keys, addresses, HTTP methods and statuses, exception names and places in files;
only these tokens are coloured, never a whole line); scripts (shell, Python, Ruby, Perl,
PowerShell, Makefile, Dockerfile and Containerfile, Nix, HCL and Terraform, R, Windows
`.bat` and `.cmd`), source code (C, C++, Rust, Go, Java, C#, JavaScript, TypeScript, Kotlin,
Swift, Dart, PHP, CSS and SCSS, SQL, Lua: comments including nested ones, strings including raw,
template and long ones, numbers, keywords, preprocessor lines, attributes and annotations;
no colouring that needs a parser, such as types), markup (XML in all its forms, HTML, where the text of
`<script>` and `<style>` is coloured as JavaScript, JSON (`application/json`, `+json`,
`importmap`) or CSS, and stays plain for templates and unknown `type`s) and Markdown (fenced code blocks in
the language named after the fence); record files (CSV, whose separator `,` `;` tab or `|` is the most frequent one outside quotes in the file's first line, and TSV, with one colour per column,
`fstab`, `crontab`, `hosts`, `passwd`, `group`) and line formats (gettext `.po`, CUE
sheets, SRT and WebVTT subtitles) and Sieve mail filters as Dovecot writes them (`.sieve`, `.siv`;
comments, strings and multi-line `text:` strings with their `${variables}`, numbers, tagged
arguments, commands and tests; compiled `.svbin` files are binary), and the source of e-mail
messages (header names and values, folded lines, quoted lines, the signature, the borders of
multipart messages by their `boundary=`, attached messages; encoded and HTML bodies stay plain;
`.eml`, and files of a Maildir by the rule that opens them as folders). The format comes from the file name, the
`#!` line and the content type. Logs are also known by rotated names (`app.log.1`,
`app.log-20240305`, `access_log`, `messages-20240305`), as files without an extension under
`/var/log`, and, for a file without an extension (or `.out`) elsewhere, by a first line that only
a log has; such a file is "JSON lines" when its first line is a whole JSON object and the
next line starts another (an ordinary JSON file has no such second line). `lastlog` and
`wtmp` are binary. The "Syntax" drop-down right of the wrap button (full
viewer only; key `S`, tooltip "Syntax highlighting (S)") shows "Auto-detect (TOML)" and
chooses "Plain text" or another format for the current file; the viewer's keys are fixed,
so there is no command for it. Preferences > Windows: "Colour text by syntax in the
viewer" (`[viewer] highlight_syntax`, default on; the quick view follows at once, a viewer
the next time a file opens) and "Largest file with syntax colours (MiB)"
(`highlight_limit_mib`, default 32): above it a file is shown plain, so large logs stay as
fast as before, until a syntax is chosen by hand. The drop-down says so: "Auto-detect
(Log file, too large to color)", with the limit, and that a syntax chosen by hand colours
the file anyway, in its tooltip and accessible description. Hex, Image and Metadata are
unaffected.
Colours are Adwaita palette colours per token kind with light and dark shades
(`.syntax-colors` in `style.css`; the contrast audit checks them in all four styles); a
search match is drawn over them.

A program's terminal colour codes (ANSI `ESC [ … m`) in a log or JSON lines file (by the
syntax detected or chosen, also with "Plain text", colours off or above the size limit)
are left out of the text view and Quick View: line numbers stay, a text search looks
through what is shown, and what is selected and copied is what is shown. Red, green,
yellow, blue, cyan and magenta text keeps its colour in the palette above (cyan as blue;
backgrounds, bold and the 256 or true colours are not shown). The Hex view shows the
bytes and searches them. Every other control sequence, every other kind of file and a
UTF-16 file are shown as they are. Tests: `tools/test-in-container.sh --ignored --filter
viewer_colours --filter multi_line_string_after_a_jump --filter search_match_stays --filter
switch_colours_off` (and `viewer_syntax_screenshots` with `LCMD_SHOT_DIR=dir` for light and
dark pictures of the viewer and the quick view).

Changed files (`viewer_widget/watch.rs`): while a viewer (F3, window or Quick View) is
shown, a local file is watched. After a change it is read again, at most once in 400 ms and
less often when reading it takes long, in the same mode, at the same line or row and with
the same search, syntax and encoding; a viewer at the end of a growing text or hex view
stays at the end. A file that only grew is indexed from its old end (told by the file's
identity and its first and last 4 KiB; a change of the middle that also appends is taken
for growth). Pictures and documents are decoded or rendered anew; a picture that cannot be
decoded yet keeps the old one on screen. A deleted or moved file stays on screen under a
banner, until a file of the name appears (Quick View follows the panel's cursor, which
leaves a deleted entry). Nothing is watched while the viewer is not shown; files inside
archives and on servers are not watched. Tests: `--filter reload_tests`.

Scrolling (all modes, no click needed; the content has the focus on open and after a
mode switch; keys are inert while an entry or popover has the focus):

| Key / input          | Text                    | Hex                          | Image          |
|----------------------|-------------------------|------------------------------|----------------|
| Up / Down            | one line                | one 16-byte row              | 40 px          |
| Page Up / Page Down  | one page                | one page of rows             | one page       |
| Home / End           | first / last line       | start / last page of file    | top / bottom   |
| Ctrl+Home / Ctrl+End | same as Home / End      | same                         | same           |
| Left / Right         | 40 px sideways          | 40 px sideways               | 40 px sideways |
| Wheel / touchpad     | scrolls                 | three rows per notch         | scrolls        |

Hex is a virtual view: it reads only the rows that fit the window (offset, 16 bytes,
ASCII), the scrollbar spans the whole file and dragging it jumps anywhere, so files of
any size scroll smoothly. Go to offset and search matches show the offset on the first
row (the matched byte selected). Text loads pages of 300 lines as you near the bottom
or top of the loaded window, so you can scroll back up through earlier lines; its
scrollbar reflects the loaded window rather than the whole file. The toggle group and
scroll keys of the quick-view pane work the same way when it has the focus.

Tests (run each in its own process on an isolated X11 display):

```sh
cargo test -p lcmd-app --bin lcmd viewer_tests:: -- --ignored --test-threads=1
cargo test -p lcmd-app --bin lcmd preferences_viewer_open_in -- --ignored --test-threads=1
python3 crates/lcmd-app/tests/viewer_smoke_x11.py   # both modes
# scrolling with real keys and wheel events (XTEST; see tests/send_wheel_x11.py):
cargo test -p lcmd-app --bin lcmd viewer_tests::inline_viewer_scrolls -- --ignored
cargo test -p lcmd-app --bin lcmd viewer_tests::separate_viewer_scrolls -- --ignored
LCMD_VIEWER_MODE=separate_window python3 crates/lcmd-app/tests/archive_smoke_x11.py
```

### Compressed files

A single file compressed with gzip, bzip2, xz or Zstandard (not a compressed TAR
archive) whose content is text opens in F3 and Quick View as that text
(`viewer_widget/unpacked.rs`), with the syntax of its name without the suffix
(`app.log.1.gz` as `app.log.1`). Text, Formatted and Preview show the content,
searched and counted as a file of its own; Hex and Metadata are those of the
compressed file, and Enter browses it as before. The content is unpacked by a
worker thread into a temporary file, removed when the viewer closes or the Quick
View moves on; at most `archives.max_preview_bytes` (10 MiB by default) of it.
The status line ends in "(unpacked)", "(unpacked, first 10.0 MiB only)", or
"(damaged, unpacked only in part: …)" with what could be read, or in "(cannot unpack: …)"
when nothing could. Of a compressed file in an archive or on
a server only what the preview size allows is read, as of any such file. A
content that is not text (an archive, a picture, a binary file) is not unpacked
into view.

As the Quick View unpacks a file when the cursor merely rests on it, the decoder
may take 192 MiB at most (`VIEW_DECODER_MEMORY` in `lcmd-formats`
`archive/streams.rs`): the xz decoder gets that as its memory limit (`xz -9`
needs 65 MiB) and a Zstandard window may be 128 MiB (`--long=27`); gzip and
bzip2 need under 4 MiB whatever a file says. A file asking for more shows
"(cannot unpack: needs too much memory to show)" and its details as always.
Browsing and unpacking archives have no such limit. GUI tests: `log_view_tests`.

A message saved by Outlook (`.msg`, `.oft`, told by its content) is shown the same
way: Text has the header, an empty line and the plain text, or the web page where there
is no other text. The status line ends in "(text of the message)" or "(text of the
message, first 10.0 MiB only)". Another file of that name shows what it did before.
GUI tests: `log_view_tests`, `message_tests`.

**Opening e-mail messages.** Enter and a double click give a message (by its name:
`.eml`, `.msg`, `.oft`, the names of a Maildir; `is_message_name`) to the default
application without reading it for that, whatever "Open archives and disk images with
Enter" says; a member of an archive or message through a temporary copy. A name that
an archive type of a plugin claims is browsed, as its other names. Ctrl+Page Down
("Browse inside") opens a message like a folder, and so does Right in the Full view:
for a `.msg` or a Maildir name in an archive or on a server it looks at the content
first (`needs_remote_probe`) and does nothing when the file is no message.

**Mailboxes in one file.** Enter, Ctrl+Page Down and Right open them like folders. A
local file is looked at when the key is pressed (`archive::is_archive_file`); a file on a
server, in an archive or, in administrator mode, on this computer off the main thread
(`LcmdWindow::needs_probe`, `probe_remote_archive`). When it is no mailbox, or cannot be
read and is not called `.mbox` or `.mbx`, Enter goes on as for any file. GUI tests:
`mailbox_tests`.

### Formatted view (JSON, JSONC, XML)

A "Formatted" button next to Text re-indents a minified or badly indented
JSON, JSONC or XML file. It shows only for a file whose syntax (found from the
file, or chosen in the Syntax list) is one of those three; TOML, YAML, INI and
HTML are readable as they are and have none. The key is 5, the command "Toggle
formatted view in viewer" (`viewer.toggle-formatted`, a shortcut-only command
like next and previous file: configurable in Preferences > Keyboard, read at
every key press, and it also works in the Quick View with the focus in the
preview, for local files); the tooltip of the button names the current key.

- The formatter is `lcmd_core::viewer::format` (see ARCHITECTURE.md): it
  changes only the white space between tokens, so the key order, JSONC
  comments, CDATA sections, comments, processing instructions and the document
  type stay as they are, and an XML element that holds mixed content, only
  text, or `xml:space="preserve"` is left exactly as written. A broken or
  truncated file is shown as far as it goes. Nesting deeper than 16 levels is
  indented as the 16th. Each value of a file with several (JSON lines) starts
  on a line of its own.
- The formatted text is made in the background into a temporary file that the
  viewer opens like a second file: the lines, the colours (the same syntax as
  the original), the line wrapping and the search all work on it, and the
  status line says "formatted". It is made for the first N MiB of the file
  where N is the size limit of syntax highlighting (Preferences > Windows, 32 MiB
  by default); the status line then says "first 32 MiB only".
- Search works on the formatted text. Go to offset and the Hex view use the
  bytes of the file: the offset box of the Formatted view leaves it for the
  Text view at that byte, and Hex shows the file as it is. Offsets are not
  carried between the formatted text and the file (the position starts at the
  top again). Text shows the raw file.
- The next and previous file keep Formatted when the next file can be
  formatted; on one that cannot (a TOML file) the viewer shows Text.
- GUI tests: `viewer_tests::separate_viewer_formats_a_minified_json_file`,
  `inline_viewer_formats_a_minified_json_file`,
  `viewer_formats_xml_and_keeps_mixed_content`,
  `formatted_toggle_is_absent_for_toml_and_follows_the_files_of_the_panel`,
  `quick_view_toggles_the_formatted_view_with_its_key` and the
  `viewer_formatted_screenshots_*` pair.

### Next and previous file

The commands "Next file in viewer" (`viewer.next-file`) and "Previous file in
viewer" (`viewer.previous-file`) step through the files of the panel the viewer
was opened from. Defaults: N and Alt+Page Down, P and Alt+Page Up. The viewer
already used none of these keys (its own keys are 1 to 5, W, S, F, Ctrl+F,
Ctrl+G, F3, Shift+F3 and the scrolling and closing keys); a plain letter is
safe there because the keys act only inside the viewer and the Quick View with
the focus in the preview, never in the panel, where letters start a quick
search. They are shortcut-only commands (no window action, menu or palette
entry) that appear in Preferences > Keyboard and the Shortcuts screen, and are
read from the keymap at every key press, so a change applies at once. They
never fire while a text entry (the find bar, the offset entry) or a popover has
the focus.

- The logic is `lcmd_core::viewer::navigation::adjacent_file`: the panel's
  entries in their order, folders (also links to folders), broken links and
  special files skipped; when any file is marked, only marked files; no
  wrap-around. The viewer takes a copy of the entries and marks when it opens.
- The toolbar starts with linked Previous and Next buttons (tooltips "Previous
  file (P)", "Next file (N)" with the primary shortcut); a button is dimmed when
  there is no file that way, and the key says "This is the first file" or "This
  is the last file" beside the buttons for three seconds (also announced to
  screen readers).
- The panel's cursor moves to each file shown; the title and the content change.
  Line wrapping and the image scale come from the settings, each file type shows
  in its own view (see "Views remembered per file type"), the encoding is
  detected again. Archive members and
  remote files are read through the VFS as F3 does there (an encrypted member
  asks for its password first; cancelling stays on the file shown).
- Quick View: while the preview has the focus (Tab), the keys move the cursor
  of the panel it follows to the next or previous file, and the preview follows;
  at the end a toast says so.

### Full screen for images

"Full screen in viewer" (`viewer.full-screen`, F11; shortcut-only like the
commands above) works while the viewer shows the preview of a picture, in its own window
and inside the main window. The image tools have a button for it, and the image
has a menu with that one item (right click, the Menu key or Shift+F10). The
Quick View has no full screen. F11 keeps whatever meaning it has elsewhere (the
terminal gets it).

- The window goes full screen and only the image stays, on black (`@dark_5`):
  no header bar, viewer toolbar or status line. The image is fitted to the
  screen (never enlarged), whatever `viewer.image_scale` says; F still toggles
  the original size. The pointer hides after two seconds without motion. The
  mode keys 1 to 4 do nothing.
- The next and previous file keys step from image to image in the panel's
  order, by file name (the formats of "Image formats" above), with the same
  marked-files rule and no wrap-around. There is no timer. A file that cannot be shown says
  why in place of the image, and the keys go on.
- Images are decoded on the viewer's worker thread, one at a time. Until the
  next one has arrived the previous one stays on screen (local files; a member
  of an archive or a remote file shows "Loading…" while it is read).
- Esc or F11 leaves full screen and keeps the viewer; the window is maximized
  or sized as before, and the image scale returns. Q, F10 and F3 close the
  viewer and leave full screen too. A window closed while the inline viewer is
  in full screen is saved as it was before.
- The code is `viewer/full_screen.rs` (window, header, pointer) and
  `viewer_widget/immersive.rs` (what the viewer hides). GUI tests:
  `--filter full_screen`.

GUI tests (`viewer/tests/viewer_tests.rs`):
`separate_viewer_steps_through_the_files_of_the_panel`,
`inline_viewer_steps_through_the_files_of_the_panel`,
`viewer_steps_through_the_marked_files_only`,
`viewer_steps_through_the_members_of_an_archive`,
`quick_view_steps_through_the_files_while_the_preview_has_the_focus`
(`--filter steps_through`); `viewer_navigation_screenshots_light` and
`_dark` save pictures with `LCMD_SHOT_DIR=DIR`.

## Size units

Preferences > General > "Size units" (`general.size_units`) sets the format of
every byte size in the UI (`lcmd_core::SizeFormat`):

| Choice | Value | Example for 1 500 000 bytes |
|---|---|---|
| Automatic (KiB, MiB, GiB) | `auto_iec` (default; old `iec`) | `1.43 MiB` |
| Automatic, decimal (kB, MB, GB) | `auto_si` (old `si`) | `1.50 MB` |
| Bytes | `bytes` | `1 500 000 B` |
| Always KiB / MiB / GiB | `fixed_kib`, `fixed_mib`, `fixed_gib` | `1 464.8 KiB`, `1.43 MiB`, `<0.01 GiB` |

Automatic formats keep three significant digits (`1.43`, `14.3`, `143`). Bytes
groups digits by three with U+202F (narrow no-break space), independent of the
locale. Fixed units show two decimals below 100 and one from 100 on, group the
integer part from 1000 on (`1 234.5 MiB`), write `0` as `0 MiB` and a non-zero
size that would round to zero as `<0.01 MiB`. The setting applies to the panel
Size column (Full, Brief, Miller; folder sizes too), the status bars, the disk
usage view, the Properties editor, Quick view folder summaries, conflict and
operation dialogs, the viewer indexing status and the sync window. Changing it
updates the open panels at once without listing again, and the Size column's
fixed width is recomputed from the widest text of the format. The size
conditions of the search form and `fmt_size*` script functions are not
affected (`fmt_size_si` uses `kB`).

## Date format

Preferences > General > "Date format" (`general.date_format`) takes a strftime
format (default `%Y-%m-%d %H:%M`; for example `%d.%m.%Y %H:%M`, `%d %b %Y`,
`%A, %d %B %Y %H:%M:%S`). It is used for the Date column, the Properties editor
and the copy/move conflict dialog (status lines, search results, the sync window
and Thumbnails tooltips show no dates). Changing it updates the open panels at
once without listing the folders again, and the Date column's fixed width is
recomputed from the widest date the format can produce ('8' digits, the longest
month and weekday names), so it fits every date. Preferences refuses an invalid
format (empty, unknown `%` code, control characters, over 64 bytes); an invalid
format in the config file is replaced by the default when used.

## File extension display

Preferences > Panels and layout > "File extension" (`general.extension_display`)
chooses how the Full view shows extensions:

- "In the Name column" (`in_name`, default): Name shows the whole file name
  ("report.tar.gz") and the Ext column is hidden.
- "Separate column" (`separate`): Name shows the name without its extension
  ("report.tar") and Ext shows it ("gz"), as in Total Commander. The split is at
  the last dot; folders ("dir.d"), dotfiles (".bashrc") and names without an
  extension keep their whole name and have an empty Ext.

The Ext column is shown only in "separate" mode and when the view mode's own
column list marks it visible. If the view mode hides Ext, Name keeps the whole
name in either mode, so no information is lost. Branch-view rows show their
relative path in Name; in "separate" mode it loses the extension too
("src/report.tar" and "gz"), the same split as the Ext column. Switching applies
at once to every panel and tab without listing again (the Name text follows its
entry through a binding; the fixed widths of the other columns do not change and
Name stays the expanding column). Brief and Thumbnails always show the full name,
F2 inline rename always edits the real full name (the base name selected), and
the quick filter and sorting (including Sort by extension) are unaffected.

## View columns

Preferences > Panels and layout > "View modes" (`settings/panel_view.rs`) lists
for a column view the usual columns (`name`, `ext`, `size`, `modified`, `attrs`,
each with a check box) and, of the others, those the view shows, each with a
"Remove from view" button. Move buttons and dragging work on the listed rows.
"Add column…" opens a dialog (`settings/column_chooser.rs`) with the other
columns in groups (Files, Git, E-mail messages, Custom columns) and a search
field, which has the focus and matches title, description and group; Enter adds
the first match, Down goes to the rows, Escape clears the search and then closes.
An added column goes to the end of the view; its row leaves the dialog. Removing
keeps the entry with `visible = false`, so its width comes back. The built-in
columns that can be added are one table, `OPTIONAL_COLUMNS` in
`lcmd-core/src/model/optional_columns.rs`.

## File comments

Command "Edit comment…" (`file.comment`, window action `edit-comment`, default
Alt+Z), the Comment column (id `comment`, added to a view like Git, see "View
columns"), the cursor item's comment in the panel status line and a
Comment row in Properties; user documentation in
[guide/files.md](guide/files.md#file-comments).
Preferences → File operations: `comments.storage` (`descript_ion` or, on Linux,
`xattr`; the choice is not offered where `Capabilities::xattr_comments` is false)
`comments.legacy_encoding` and `comments.keep_in_sync` (on by default).

* **Core:** `lcmd-core/src/fileops/comments/`: `descript.rs` is the format (`DescriptIon`:
  parse and write, escapes, quoting, the `0x04 0xC2` multi-line mark, BOM/UTF-8/
  legacy decoding with `CodePage::decode_lossy`, unknown lines kept in order,
  exact then case-insensitive matching), `store.rs` reads and changes a folder's
  file through any `Vfs` (`DescriptStore`: `locate`, `read`, `update` as one
  read-modify-write, write to a temporary sibling then rename, removal of an
  empty file, `transfer` for moving the comments of many names between folders
  in one write per folder; each folder's read-modify-write holds a process-wide
  per-folder lock, so dialog saves and job transfers never lose an update; the
  case-insensitive fallback of a name skips entries whose own name is a file of
  the folder, see `DescriptIon::get_among`/`set_among` and
  `FolderComments::among_files`), `sync.rs` (`CommentSync`: the setting;
  `CommentBatch`: what a copy, move, rename or delete job did, applied at the
  end of the job in one write per folder, an xattr read before the item moves;
  `with_warning` adds the failure to the outcome), `filter.rs` (`CommentFilter`,
  the search criterion), `xattr.rs` the extended attribute (rustix), and
  `mod.rs` `FolderComments`, the lookup table a tab holds.
* **Jobs:** `Copy`, `Move`, `Delete` and `Rename` (`lcmd-core/src/fileops/ops/`) split
  their `run` into `run_items`, which records each finished item in a
  `CommentBatch`, and a wrapper that applies the batch; the app hands the
  setting to every submitted job with `Operation::set_comment_sync`
  (`Operations::submit_with`). The jobs of multi-rename (`rename/job.rs`) do the
  same with their own batch, also when they are cancelled. Tests:
  `ops/comment_sync_tests.rs`, `rename/job/tests.rs`.
* **Search:** `SearchQuery::comment` (`CommentFilter`), the Comment contains row
  of the search window (`search/search_form.rs`).
* **Column width:** with an automatic width the Comment column expands over the
  free width with a minimum of six characters and Name does not expand
  (`PanelView::configure_columns`); a narrow panel drops it like any other
  column (see the Name column's minimum above).
* **State:** `TabState::comments` (`Arc<FolderComments>`), set by
  `Msg::SetComments` (whole, or merged for the names read file by file) and cleared
  by `navigate`; `SortKey::Comment` sorts by it (`SortSpec::sort_with_comments`
  from `store::sort_listing`); `TabState::visible_entries` treats `descript.ion`
  as hidden.
* **App:** `lcmd-app/src/tools/comments_ui.rs`. After a listing finished or changed
  (`LcmdWindow::dispatch`, `comments_after`) `plan` decides what to read: the
  `descript.ion` the listing shows when its size or time changed (the folder
  watcher refreshes the listing), or, with attributes, the cursor item and the
  rows of a shown or sorted Comment column. Reads run on a thread and answer with
  `Msg::SetComments`; the dialog writes on a blocking thread and answers the same
  way. The panel gives each `EntryObject` the `comment` (one line) and
  `comment-tip` (full text) properties; the status line appends the cursor
  item's comment (`PanelView::update_cursor_comment`, also on cursor moves).
  `LcmdWindow::comment_denial` is the policy of the command ("edit-comment" is
  one of `POLICY_ACTIONS`).
* **Tests:** `comments/tests.rs` (format, proptest, store on the local file
  system), `comments_ui::plan_tests`, reducer tests in `model/store/tests.rs` and the GUI tests
  in `tools/tests/comments_tests.rs` (`tools/test-in-container.sh --ignored --filter comments`).

## Owner column

Built-in column `owner` ("Owner"), added to a view like Git and Comment (see
"View columns").

* **Core** (`lcmd-core/src/tools/owner.rs`, `OwnerSource`): the name a backend
  gives (`archive.user`, `gvfs.owner`, `adls.owner`), else the numeric id:
  looked up in the accounts of this computer for local, `admin:` and Trash
  locations, shown as a number for any other; empty without an id.
  `SortKey::Owner` (`SortSpec::sort_with_owners`, also in branch views) orders
  by name, then number, then entries without an owner; ties by name.
* **App** (`lcmd-app/src/tools/owner_names.rs`): after a message, the ids of the
  tabs that show the column or are sorted by it are looked up on a worker
  thread, once per id and process. The answers arrive as
  `Msg::SetAccountNames`; the cells (`EntryObject` property `owner`) follow. A
  cell is empty until its name is known.

## Custom columns editor

Preferences > Panels and layout > "Custom columns"
(`settings/columns_editor.rs`), below "View modes". One row per definition of
`[[custom_columns]]` (title, template, or why it is ignored) with Edit,
Duplicate and Remove, and "New custom column…". The form: Title, "Ready-made"
(`CUSTOM_COLUMN_SAMPLES`, fills the template, the alignment and an empty
title), Template, Alignment, a preview of the file under the cursor of the
active panel and up to four neighbours, and one switch per column view mode
under "Show in views" (a new column: on for the view of the active panel; a
duplicate: as the original). The id is made from the title when the column is
added and never changes; it is shown only for a definition that is ignored.
Add or Save is insensitive while the template is empty or does not compile (the
message with line and column is below the field) or, for a new column, without
a title. Adding or saving is also refused, with the reason, while the preview
fails: a script limit is reached, or the template fails for every file shown
(folders are not counted). The preview renders on a worker thread. Remove acts at once (with
Undo) and takes the column out of every view mode. Every change is saved at once and reaches
all windows; open Preferences in other windows follow.

The template field is coloured and completed like the Multi-rename masks
(`dialogs/script_editor.rs`), only inside `{…}`: the list opens after two
characters, a dot or `entry["`, and with Ctrl+Space; Up, Down, Page Up and
Page Down move, Enter or Tab insert, Escape closes the list and leaves the
form open. Without a list, Enter is Add or Save and Tab moves on. A property
row shows its value for the file under the cursor, or "no value".

## E-mail message columns

"Sender", "Subject" and "Message date" (`custom:mail:sender`, `…subject`,
`…date`) are added to a column view like Git (see "View columns"); they are not
definitions of the Custom columns editor. A cell is
empty until its message is read; the list never waits. Sorting by one of them
reads every message of the folder: the spinner of the status line turns (its
tooltip and an announcement say "Reading the files to sort them") and the list
is sorted again when all are read. The same goes for sorting by a field of a
plugin. No toast is shown for a message that cannot be read.

## Git status

Preferences > Panels and layout > "Show Git status" (`panels.git_status`, on by
default) and the **Git** column of a column view mode (id `git`, added to a view
as described in "View columns"). Code: core `lcmd-core/src/tools/git.rs` (the
`git status --porcelain=v2 --branch -z --ignored=matching` parser, `GitStatus`,
`GitView::cell` for one entry, `GitMark`), `lcmd-core/src/tools/git/service.rs` (the
`git` runner: `GitService`) and the app's `lcmd-app/src/tools/git_view.rs` (texts,
colours, the shared service, the on/off switch).

* **Where it lives:** `TabState::git` (a `GitView`: the status plus the folder's
  path inside the working tree), set by `Msg::SetGitView` and cleared by
  `navigate` when the location changes. `SortKey::Git` sorts by the mark rank
  (`SortSpec::sort_with_git`, called from `store::sort_listing`); the header click
  maps the column id `git` to it. The panel gives each `EntryObject` the `git`,
  `git-tip` and `git-class` properties; the cell binds to them, so a status that
  arrives after the listing updates the rows in place.
* **Changes made elsewhere:** `lcmd-app/src/window/git_watch.rs` keeps one
  watcher per repository that a tab (of either panel, background ones too)
  shows; `sync_git_watches` starts and ends them after each message that is not
  a mere cursor move. What is watched comes from `GitWatchPlan`
  (`lcmd-core/src/tools/git/watch.rs`): the folders of `HEAD`, `index`,
  `packed-refs`, `config`, the current branch and its upstream (or
  `reftable/`), following a `.git` file (worktree, submodule) and the checked
  out submodules. The watcher's thread sleeps until something is reported, waits
  300 ms for quiet (at most 2 s), and asks for the status only when one of those
  files differs, so lock files and reading are ignored; `git status` itself
  writes nothing. No polling and no timers; nothing on network file systems. On
  Windows a Git folder inside its working tree is watched from the tree's root,
  so that the tree can still be renamed.
* **When it runs:** `LcmdWindow::request_git_status` at every
  `Effect::LoadListing` of a local folder (navigation, F5) and after every
  `ListingDelta` (folder monitor, file operations). Never for remote,
  archive or virtual locations, nor for network mounts (`needs_polling`). The
  answer comes back as a message from the worker thread; an answer for a
  location the tab has left is dropped by the reducer.
* **The runner:** a folder without a `.git` entry on its path to the root never
  starts `git`. Otherwise `git rev-parse --show-toplevel --show-prefix`, then
  `git status --ignore-submodules=dirty` in the top level, as `git
  --no-optional-locks -C <root> -c core.fsmonitor=false -c
  core.untrackedCache=false -c core.hooksPath=/dev/null -c protocol.allow=never
  -c status.submoduleSummary=false …` with `GIT_OPTIONAL_LOCKS=0` and
  `GIT_NO_LAZY_FETCH=1`, an argument list (no shell), no path ever given as an
  option, `GIT_DIR`/`GIT_WORK_TREE`/`GIT_INDEX_FILE` removed from the
  environment, no console window on Windows. 5 second timeout (the process is
  killed, nothing is shown, one line is logged); a refusal (exit status 128, for
  example `safe.directory`) shows nothing; a missing `git` is logged once.
  Browsing must never run a program configured by the repository, so lcmd
  disables the repository's filter drivers and fsmonitor (and fetching, hooks
  and submodule recursion) when it reads the status: a `git config
  --get-regexp` query lists the filter drivers and `protocol.<name>.allow`
  entries first and each is overridden with `-c`; if that query fails or a name
  cannot be overridden, `git status` is not run (the module documentation of
  `service.rs` lists every key and why). The
  result is cached per working tree (a request is answered from the cache first,
  then freshly) and runs in one repository are 300 ms apart; requests that arrive
  while one runs are served by one more run.
* **Check by hand:** `lcmd --config-dir DIR --left REPO --right ELSEWHERE
  --screenshot out.png` with `columns = [{id="name"},{id="size"},{id="modified"},
  {id="git"}]` in `DIR/settings.toml`: marks in the Git column, `branch main` and
  `changes` in the status bar of the left panel, nothing on the right.
* **Tests:** core unit tests in `lcmd-core/src/tools/git/tests.rs` (parser fixtures, a
  real temporary repository, repositories whose filter drivers or ssh command
  must not run, a fake `git` that hangs, fails or records its arguments); GUI tests in `tools/tests/git_status_tests.rs` (ignored; `tools/test-in-container.sh
  --ignored --filter git_`): column values, branch, sorting, refresh, the
  setting, a non-repository folder and a hanging `git`. They skip without `git`.

## Running programs (Enter)

Enter on an executable file of a plain local folder runs it by the launch
rules ([guide](guide/files.md#running-programs)); Shift+Enter ("Open as document") opens it as a
document and is also in the item menu of a program. Smoke by hand: in a
scratch folder make a shell script with `#!/bin/sh` and `chmod +x`, press Enter
(a terminal window shows the output and waits for Enter), copy `/bin/true`
there and press Enter (nothing visible, no window), `chmod +x notes.txt` and
press Enter (opens in the text editor). The extensionless script has the
executable icon. In the Flatpak (no terminal window can be started:
`external_terminal::out_of_reach`) a program that is to run "in a terminal
window", and a user command for an external terminal, run in the terminal
panel, which takes the keyboard; a build without the panel says that it cannot.
Preferences > General > Launch rules lists the rules with a
name mask entry, a kind drop-down, an action drop-down and move up, move down
and remove buttons; every change is saved at once. A rule with "Open with…"
also has a button with the application's icon and name ("… (missing)" with a
warning when it is gone), which opens the application chooser in its pick-only
mode (title "Choose application", button Select, no "Always use"). Choosing the
action without an application opens the chooser at once and cancelling it
shows the former action again. The kind "Any file" offers "Open as a document"
and "Open with…" only; with an empty mask the row has a warning icon and the
subtitle "Matches every file, programs too". Enter on a file matched by such a
rule starts the application; folders and browsed archives are not touched.
GUI tests: `run_program_tests`, `open_rule_tests` (ignored).

## User commands

Preferences > User commands (page id `user-commands`, setting key
`user_commands`, [guide](guide/customization.md#user-commands)) lists the commands that run a
program or a script as a boxed list: the title, `user.<id> · program arguments` as the
subtitle (an error problem replaces it in the `error` style) and the icon
buttons Edit and Delete and a "More actions" menu button with Duplicate
command, Move command up and Move command down (the last two greyed out at the
ends of the list; after one of the three the focus is on the menu button of the
command moved or made), and an "Add command" button. Activating a row edits it. Edit and Add open a
form dialog (type B, `LARGE_WIDTH`, scrolling in a low window) with the
fields Title, Id (follows the title until edited), Icon name, Category,
Program, Arguments (one per line, monospace) with the list of placeholders,
the drop-downs "Run in" (folder of the active or other panel, a chosen folder
with its Folder field) and "Run" (background, embedded terminal, external
terminal) and the switches Show the output (background only), Refresh the
panels afterwards, Ask before running and Run through the shell. The error
line under the fields names the first problem (bad or repeated id, no
program, no folder, a template that does not parse with the argument number)
and keeps Save and Test run insensitive. Test run runs the form's command on
the files the main window's panels show and says over the form that it finished
(or was started in the terminal), also when it prints nothing. After saving, the
focus is on the row of the command.

When a command runs, `{ask:…}` prompts come first (one form with an entry per
prompt: Cancel, Run), then "Ask before running" (a question that shows the
command line: Cancel, Run), then the program starts. Failures are a toast that
names the command ("Command X failed: …": program not found, exit code, a
placeholder without a file, a place that is not local, too many files). With
"Show the output" an output window (type B) shows the command line, the
status ("Exit code N", in the `error` style when not 0), the text (selectable,
at most 4 MiB, then "Output truncated") and Copy output and Close buttons.

The form's "Runs" drop-down (A program, A script) switches between the
program fields and the script field: the Rhai editor of Multi-rename
(monospace, colours, completion with Ctrl+Space offering the user command
variables and functions) with a caption listing what a script can use. The
Program, Arguments, Run, Show the output, Refresh and Run through the shell
rows are hidden for a script; "Ask before running" then shows each program
the script starts. A script that does not compile names its line in the error
line. The list shows "Script: first line" as the subtitle of a script.

While a script runs, its questions are dialogs: `ask` a form with the prompt,
an entry with the default and Cancel/Continue; `choose` the same with a drop-down;
`confirm` a question with No/Yes; "Ask before running" a question
"Let X run this program?" showing the program and its arguments
(Cancel/Run), with a check "Also the other programs of this run" (off each
time; counts with Run only, for this run) over the line "The later commands are
not shown before they run.". After a second a toast "Running X…" with a Cancel button
stays until the script ends. Errors are a toast "Command X failed: script
error at line L, column C: …"; Cancel ends with "X was cancelled".

GUI tests (`commands/tests/user_commands_tests.rs`, ignored):
`tools/test-in-container.sh --ignored --filter user_commands_tests` (add a
command in Preferences, shortcut, toolbar, marked files, no marks; asked value,
confirmation, output window; list editor and validation; the embedded terminal;
an external terminal replaced by a script; a script command added in
Preferences that marks files by size and copies them to the other panel from
its shortcut; a script's questions and its error line). Screenshots, light and dark:
`LCMD_SHOT_DIR=DIR tools/test-in-container.sh --ignored --filter user_commands_tests`.
The accessibility audit covers the page, the form and the dialogs
(`a11y_audit_user_command_dialogs`).

## Context menu

A right click in a panel activates that panel, moves the cursor to the clicked
row and opens a menu at the pointer. It works in every view (Full, Brief,
Thumbnails, Miller columns, custom views) and in virtual listings (search
results, branch view, disk usage), whose entries are real files. The Menu key
and Shift+F10 (command "Show context menu", `panel.context-menu`, configurable
like every shortcut) open the same menu at the cursor row.

Item menu, in three sections: Open, Open with (the applications for the type and
always "Open with other application…", see the
[guide](guide/files.md#opening-a-file-in-another-application)), Unpack… (local
archives and disk images, one or several marked); Cut, Copy, Paste (on a folder:
"Paste into folder"; the item is greyed out while the clipboard holds neither
files nor text or an image), Pack… (where there is no Unpack…); Rename, Move to
trash, Properties and More.

The menu has to fit a maximized window on a 1280x800 screen with a top bar and a
bottom panel (724 px high), above or below the middle row, without scrolling:
each of its pages is at most 362 px (GUI tests `menus_fit_a_small_screen…`, also
in German and Polish). So only what most people use is at the top; a new entry
goes under one of these:

- "Open with", after "Open with other application…": Browse inside, Open as
  document, Open as administrator. Where there is no "Open with" (folders, items
  inside archives), they are in "More".
- "More": Delete permanently, Copy full paths, Copy names; then Pack… (only for
  archives, which have Unpack… at the top), Create
  link…, Calculate size (folders), Change attributes, File tools (Compare by
  content, Split file…, Combine files…, Verify checksums…, the marking of
  duplicates) and Plugins.

"Move to trash" is left out inside archives and while "Move deletions to Trash"
is off; "Delete permanently" then takes its place at the top. The entries are the
same `win.*` actions as the menus and keys, so the operation policy greys out
what the location does not allow (for example Cut and Rename inside an archive,
and Paste inside one that nothing can be added to). Open on a folder inside an
archive enters it and is not greyed out.

On servers and cloud storage the item menu is Cut, Copy, Paste, Rename, Move to
trash (only where the location has a trash, else Delete permanently, whose
question then offers no trash), Properties and More (Delete permanently beside
the trash, Copy full paths, Copy names, Change attributes only with the built-in
SFTP client), with Pack after Paste, plus Open and Open with on GVfs places. Rename and Delete permanently are greyed out
where the location cannot do them.

In the trash (`trash:///`) the item menu is Restore, Copy, Copy full paths,
Copy names, Delete permanently, Properties and Calculate size (folders); the
menu of the empty space is Empty trash and Refresh.

Marks: on a marked row the menu acts on all marked rows, like the keyboard
commands. On an unmarked row it acts on that row only while the menu is open;
the marks are kept (they are not replaced by the clicked row).

Right click on empty space below the rows (or on a Miller side column) opens the
folder menu for the current folder: Paste (greyed out with an empty clipboard),
New folder, New file…, New disk image…, Open terminal here (local folders), Refresh and Properties. Escape
closes either menu and the focus returns to the panel list.

**The system's menu** (Windows only; `panel/interactions/system_menu.rs`).
"System menu" is the last entry under "More", and at the end of the folder menu,
where the system has a menu for the items (`lcmd_shellmenu::protocol::Request::new`: local or
network paths, all in one folder, no name that ends in a dot or a space).
`general.right_click` (Preferences > Panels and layout > "Right click opens") is
"lcmd's menu, with “System menu” in it" (`lcmd_with_system`, the default), "Only
lcmd's menu" (`lcmd`) or "Only the system's menu" (`system`). Shift+right click
opens lcmd's menu whatever it says, and so does a right click where the system has
none. The Menu key and Shift+F10 stay with lcmd's menu; the command "System menu"
(`panel.system-menu`, no default shortcut) opens the system's at the cursor row
with every choice, or lcmd's where there is none. On other systems there is no
entry, command or setting. A helper program shows the menu ("System menu" in
ARCHITECTURE.md): a toast says when it is missing, does not show a menu in time,
crashes, does not find the files or cannot get the keyboard. Local panels are
reloaded when a command was chosen, when it is over, and when the window becomes
active again. GUI tests: `system_menu_tests` (a test switch offers the menu, a
script plays the helper).

Files in archives and on servers: a selection with any item that is not a local
path goes to the clipboard, or into a drag, as a value only lcmd reads (the
boxed `LcmdInternalFiles`: the locations and the cut flag, handed over in the
process without serialising), plus the empty marker format
`application/x-lcmd-files`; no names or URIs are offered as text. Local-only
selections keep the file list and URI formats. Ctrl+C and Ctrl+X then show
"Copied/Cut {n} items. They can be pasted only in lcmd", a drag "These {n} items
can be dropped only in lcmd", and with nothing to copy (the cursor on `..`)
"Nothing to copy. The clipboard is unchanged". Paste and drop start the F5/F6
jobs, so the policy, conflict questions, passwords and Undo are the same. Into a
ZIP or TAR that is the job of F5 (`AddToArchive`): local sources only (others
are refused with F5's reasons), no Undo, no move in. A member of the same name
(as the panel shows it; of a TAR its last copy) brings up the conflict question
with the member's location, size and date, "Overwrite if smaller/larger" too,
but not "Rename existing" or "Resume". All questions are asked while the job
scans, before the archive is written; Abort, or skipping everything, leaves the
file untouched. Folders merge (a folder that is there keeps its own entry); a
file against a folder can be skipped or renamed, Overwrite reports it as failed.
Paste and drop always ask; F5, which has no dialog here, follows
`file_ops.conflict_policy`. If another program writes the archive while a
question is open, the job fails and nothing is added. GUI tests:
`f5_asks_before_replacing_a_zip_member`, `…_tar_member`
(`operations/tests/policy_ui_tests.rs`). Copy and Move to a folder that has a
folder of the name ask "Folder already exists" (`ConflictOffers::folders`): the
"if newer", "if smaller" and "if larger" actions merge the two and are decided
for each file inside (`ops/merge.rs`; GUI test
`overwrite_if_newer_is_decided_for_each_file_of_a_folder`). Unpack names the member
(`a.zip!dir/x`) as the source and shows the size and time of both sides
(`Member` in `ops/archive/conflicts.rs`; GUI test
`a_member_that_is_there_is_described_like_the_existing_file`), also in an
administrator session, where the source is a staged copy (`JobCtx::shown`). A move of items from places that cannot delete
(each source's own file system, not the panel's) is refused before a job starts,
as a whole, with F6's reason. A source gone by then fails with the job's error,
and moving items into the folder they are in does nothing (a paste of a cut
says "{n} items are already in this folder"). A copy pasted or dropped into the
folder its items are in makes `name (1).ext` copies (folders `name (1)`) without
a question (`CopyOptions::duplicate_in_place`); F5 and Shift+F5 are unchanged. A
drag defaults to move within one archive or server (SMB share, cloud bucket)
and to copy between places; Shift moves, Ctrl copies. "Paste into folder" of the
context menu takes these files too. The logic is `lcmd_core::clipboard_files`;
GUI tests: `panel/tests/clipboard_tests.rs`.

Where a drop goes (`panel/interactions/drops.rs`): onto a folder row (or a link
to a folder) into that folder, onto ".." into the parent folder, and onto a file
or the empty space of the list into the folder of the panel. The row under the
pointer is highlighted (`.drop-row`, else the whole panel is); a drag never goes
onto a tab. The rows of results lists are real folders and take files too, though
the list itself does not. A folder dragged onto itself or into its own contents
is not accepted, nor is a local folder the user cannot add to (except by the
administrator; `lcmd_core::platform::folder_access`, asked off the main thread
with the effective user, so a row is highlighted until the answer is there, and
also when it cannot be told): the pointer shows that and a drop does nothing. Where the
panel as a whole takes nothing (a read-only archive or mount, the trash), no row
is highlighted and the drop says why, as on the empty space. The move-or-copy
default is decided for the folder of the row, and the job, its questions and
Undo are those of any drop. GUI tests: `panel/tests/drop_rows_tests.rs`.

Files and Windows Explorer (`panel/interactions/windows_clipboard.rs`): GTK
neither writes nor reads Explorer's formats, so lcmd does, with `clipboard-win`.
Copy and Cut of local files write `CF_HDROP`, "Preferred DropEffect" (copy and
link, or move) and `text/uri-list`, all at once and not through GDK, so they can
be pasted after lcmd is closed. Writing empties the clipboard, which GDK notices
like a copy in another program; anything lcmd copies through GDK (files in
archives and on servers, text) empties it again, so no older file list stays
behind. Paste takes a `CF_HDROP` list first, from Explorer or from lcmd, reads it
on a worker thread and starts the normal job; a cut is moved, and the clipboard
emptied when the job has succeeded without skipping anything and the clipboard
still holds that list (its sequence number). When Explorer pastes lcmd's cut it
moves the files but cannot say so (that needs an OLE data object), so the list
stays on the clipboard until something else is copied. A list with a relative path, a
device path, `.` or `..`, or a drive or share as a whole pastes nothing, with a
toast; lists are limited to 32 MiB and 100 000 paths. Bytes and checks:
`lcmd_core::windows_clipboard`; GUI tests (real clipboard, Windows):
`panel/tests/explorer_clipboard_tests.rs`.

Dragging to Explorer (`panel/interactions/windows_drag.rs`): GTK offers a drag
as `text/uri-list`, which Explorer does not take, so a drag of local files also
offers Explorer's "Shell IDList Array", built from the shell's items on a worker
thread when a program asks for it. It offers no "Preferred DropEffect", so
Explorer chooses as it does for its own files (move on the same drive, else
copy; Ctrl copies, Shift moves). Explorer moves the files itself; lcmd never
deletes anything after a drag, so a target that would leave that to lcmd gets a
copy. If the shell cannot name one of the files (a name ending in a dot, a file
gone meanwhile), nothing is handed over and a toast says so. Files in archives
and on servers are not offered. A button released before Explorer has the list
(a fraction of a second even for a thousand files) cancels the drag. Bytes:
`lcmd_core::windows_drag`; tests (Windows): the module's own and
`panel/tests/explorer_drag_tests.rs`.

How a drop learns about the keys (`panel/interactions/drops.rs`): GDK's drag and
drop events have no modifiers. On Wayland the compositor applies them and tells
the panel one action: the one a key forces, else the one the panel prefers. So
while a drag hovers the panel answers every enter and motion with what a drag
without keys does there, and the drop does the selected action, which is also
what the pointer shows. For a drag from another program the file list is read as
soon as the drag is over a panel; until it is there the panel prefers a copy. If
the compositor gave no answer, the drop does what a plain drag does; an action
that may still be the answer for the panel the drag came from (within 250 ms)
does not move files where a plain drag copies. On X11, Windows and macOS lcmd
asks the display for the modifiers. Windows is the exception twice: the keys
of another program's drag are not believed (lcmd does not have the keyboard
focus, so what it reads is stale; the drop action tells whether Ctrl is held,
Shift is not seen), and the offered actions are narrowed to the one lcmd
prefers, so what the source forces is read at the motion, before lcmd answers.
The source of a drag is never told "moved",
which asks some programs to delete their files: lcmd finishes the drop as a copy
(as not taken when the source offers no copy), and its own job removes the
sources after copying them. KWin keeps the action it selected before the drop
instead, as it does for every target.

Clipboard content that is not files: Paste (Ctrl+V, the menus, the palette)
with text or an image on the clipboard opens "Paste as new file" and asks for
the file name (preselected `Pasted text.txt` / `Pasted image.png`, the base name
selected, `(2)`, `(3)` … when taken). Empty, invalid and existing names show an
inline error and disable Create; Enter creates, Escape cancels. The dialog shows
the image with its size or the start of the text. Images keep their PNG, JPEG,
GIF, WebP or BMP bytes when the clipboard offers them, else they are saved as
PNG (when the clipboard offers both an image and text, the image wins);
text up to 64 MiB is saved as UTF-8; links count as text. The file is
written atomically into the panel's folder (or the folder item) and never
replaces another file; archives and read-only folders refuse with a toast.

## Properties editor

Alt+Return (command "Properties"), Properties in the item or folder menu and Calculate size
open one dialog for the marked items (else the item under the cursor; the folder menu's
Properties is for the current folder). Change attributes opens the same dialog on its
Permissions page. The title is the item name ("3 items" for several). Cancel or Escape closes
it; with unapplied edits they ask "Discard changes?". The pages (switcher at the bottom):

- **General**: icon, name (a rename field with its own apply button, which renames at
  once through the normal rename operation; disabled for several items and where the file
  system does not allow renaming), type and MIME type (a symbolic link to a folder is a
  "Link to a folder" with the folder's type; a link to a file has the MIME type of the
  target, going by its name; a broken link has none), location (with a copy button), the
  link target of a symbolic link, the default application, the size (a file: exact bytes and
  the size formatted per Preferences > General > Size units; folders and several items are
  calculated in the background with a Cancel button, also with the file and folder counts)
  and, for one item, modified, accessed and created times in the configured date format.
- **Permissions**, by the file system's model: on Unix a Read/Write/Execute grid for
  owner, group and others, the special bits (set user ID, set group ID, sticky), the octal
  and the symbolic form (kept in sync with the grid and editable; disabled while bits are
  mixed), owner and group lists and the modification time (`YYYY-MM-DD HH:MM:SS`, local time,
  with a Now button). With several items a bit that differs is shown mixed (inconsistent
  check); it stays as it is unless clicked, and only the edited bits are changed, every
  item keeping its other bits. Only the owner or an administrator can change the group
  and only to a group the user belongs to; changing the owner needs an administrator; the
  reason is shown under the heading and the control is insensitive otherwise. On Windows
  file systems the page offers Read-only, Hidden, System, Archive, Temporary, Offline and
  Not indexed for search; Compressed and Encrypted are shown only. Where the file system has
  no permissions (remote locations, archives that store none) the page explains why. The mode,
  owner and group that archives (TAR, ZIP, 7z, …) and file systems in disk images store are
  shown as rows of text, read-only, with the reason under the heading; the owner is shown as
  stored (the name if there is one, and the number), not looked up on this computer. On servers
  opened with the built-in SFTP client the permissions and the modification time are changed
  as for local files; owner and group are shown as numbers, insensitive, with the reason.
  With folders
  selected, "Contained items" extends the change to all contained items, only files or only
  folders, and "Execute only for folders" (chmod `X`) keeps the files' execute bits. Apply
  (enabled only after an edit) submits one job (listed in the jobs menu, per-item errors
  appear in its toast) and closes the editor; the panels refresh when the job ends. The
  edits are relative: Apply changes what was edited, not everything shown.
- **File system**: the type, mount, space, name rules and features of the file system of
  the first item (a note says so for a selection).
- **Details**: file metadata for single local files that have some (images with size, colour
  and camera data, audio and video properties and tags, text encoding and lines, PDF
  information), read on a worker. Video files (MP4/QuickTime, Matroska/WebM, AVI, MPEG-TS
  and M2TS, Ogg Theora) show the groups General (format, duration, overall bit rate,
  title, encoder, muxer), one group per video track (codec, resolution, display aspect
  when it differs, frame rate, bit depth, language, name), one per audio track ("Audio",
  or "Audio 1", "Audio 2" …: codec, channels as Mono/Stereo/5.1/7.1, sample rate,
  language, name) and Subtitles (languages and formats). Not every container records
  every field: MPEG-TS and Ogg have no duration, and MPEG-TS shows the resolution only for
  H.264 and MPEG-1/2 video. Audio-only Matroska (`.mka`) is shown as audio. WMV/ASF and
  FLV are not described. Scripts show their `#!` interpreter with the text statistics.
  Executables and libraries (recognised by their contents, not the name) show General and
  Linking groups: ELF (32/64-bit, either byte order) the type (executable, shared library,
  position-independent executable, object file, core dump), architecture, word size, byte
  order, OS ABI, GNU build ID, whether it is stripped, static or dynamic linking, the
  interpreter, the needed libraries (the first 16, then "and N more"), SONAME, RPATH and
  RUNPATH; PE/COFF (`.exe`, `.dll`, `.sys`, EFI) PE32 or PE32+, the type (executable, DLL,
  driver), architecture, subsystem, link time (shown as "Not a date" when it cannot be
  one: reproducible builds store a hash there), linker version, the .NET runtime version
  and the imported DLLs, plus a Version group from the version resource (description,
  company, product, file and product version, copyright, original file name); Mach-O the
  type, architecture (all of them for universal binaries, the first one described in
  detail), word size, byte order, minimum system version, UUID, dynamic linker, linked
  libraries, install name and run paths. Java class files, which share the universal
  binary magic, are not mistaken for Mach-O. The file is only read, never loaded. The page is hidden for other files and remote locations
  (files are never downloaded for it).

Not supported: ACLs, extended attributes, Windows owners, changing compression or
encryption, and attribute changes on non-local backends. Tests:
`tools/test-in-container.sh --ignored --filter properties` (`LCMD_SHOT_DIR=dir` saves a
screenshot of every page in both colour schemes with `properties_screenshots`).

## New file, links and copying names

All four commands are in the command palette, can be rebound and are refused
(greyed out, toast with the reason) where the file system cannot do them (see
"Commands the file system does not allow").

- **New file…** (Shift+F4, Files menu, folder context menu): a dialog with the
  name "new file.txt", the part before the extension selected. Create (Enter)
  makes the file with an atomic create (an existing name is never opened for
  writing), puts the cursor on it and opens it as F4 does. A name that exists
  shows "\"name\" already exists" with Cancel and Open existing file; a
  folder of that name, a name with a slash or a name the file system cannot
  store keeps the dialog open with the reason. Network locations get the file
  but no editor (editors need a local path). Tests: `--ignored --filter
  quick_commands_tests` (`LCMD_SHOT_DIR=dir` saves screenshots of the dialogs).
- **New disk image…** (Files menu, folder context menu, command palette,
  command `file.new-disk-image`, action `new-disk-image`; no default
  shortcut; `operations/new_disk_image.rs`): a dialog with the name
  ("floppy.img", or "floppy (2).img" and so on while the folder lists that name;
  the part before the extension selected), the size (360 KB,
  720 KB, 1.2 MB, 1.44 MB selected, 2.88 MB) and an optional volume label.
  A taken name, a name the folder cannot store and a label FAT cannot store
  are refused under their field while typing, and Create is greyed out. A name
  taken in the meantime is refused at the write, never overwritten. The image
  is written on a worker thread, under a temporary name where the file system
  does not replace files atomically; closing the dialog stops it. The cursor
  goes to the image. Refused where New file is. Tests: `--ignored --filter
  new_disk_image`.
- **Copy here** (Shift+F5, Files menu, command `file.copy-here`, action
  `copy-here`; `operations/copy_here.rs`): copies the marked items, else the
  cursor item, into the folder they are in. One item: a name field with the
  name and the part before the extension selected (the whole name for a
  folder); Copy and Queue (F2) wait until the name is a single valid name
  (no slash, not `.` or `..`) that differs from the old one, and the error row
  says why once the name has been edited. Several items: the field is a name
  mask (default `*_copy.*`, hint below it) checked by
  `name_mask::first_unchanged` (a mask that leaves a name as it is is refused);
  a mask that gives two items one name goes through the "already exists"
  question. The job is a normal Copy (`exact_destination` for one item,
  `rename_mask` for several; progress, Queue, conflicts, Undo), and the cursor
  goes to the new copy (the first when there are several). Availability is
  Copy's into the panel's own folder (`policy_ui::decide`): refused in search
  results and inside any archive (its own message, "Copy here is not
  available inside archives"). Tests:
  `--ignored --filter copy_here_tests` (`LCMD_SHOT_DIR=dir` saves screenshots).
- **Create link…** (Ctrl+Shift+F5, Files menu, item context menu): fields Link
  name, Points to, Type (symbolic link or hard link) and Target path (absolute or
  relative; insensitive for hard links). With several items: Create links in
  folder, one link per item. The job asks about existing names like a copy;
  "Overwrite if newer", "smaller" and "larger" compare the item the link points
  to with what is there (a folder has no size, and nothing unknown replaces).
- **Copy names** and **Copy full paths** (Ctrl+Alt+C, Ctrl+Shift+C; Mark menu,
  item context menu): text, one line per item, for the visible marked items,
  else the cursor item (never the whole folder). In the context menu: all
  marked items when the clicked row is marked, else only the clicked row.
  The toast says "Copied 3 names" or
  "Copied 1 path"; it replaces an earlier toast at once.
- **Save file list…** and **Copy file list…** (Mark menu, command palette; no
  default shortcut; `save-file-list`, `copy-file-list`): one dialog
  (`tools/file_list_ui.rs`). Items: Marked items (when some are marked), Focused
  item (nothing marked), or Whole folder (what the panel shows, so the results
  of a search or branch view); the default is the marked items, else the whole
  folder. "Include subfolders" walks real folders (never symbolic links)
  through their file system on a worker thread, depth first, each folder's
  items by name; after 0.4 s a "Making the list" dialog counts the items and
  has Cancel. Columns (switches, written in the fixed order name, full path,
  size, modified, attributes, comment, then the custom columns): size is empty
  for a folder unless its size was calculated; attributes are `drwxr-xr-x` or
  the Windows letters `RHSA`; the comment is read from `descript.ion` or the
  extended attribute as in Preferences. Format: aligned text (padded by display
  width, sizes right-aligned), one item per line (the first chosen column, no
  header), CSV (RFC 4180, CRLF), TSV (tab, line break and backslash escaped
  as `\t`, `\n`, `\r`, `\\`). Sizes: bytes or the panels' unit format; dates:
  ISO 8601 with the local offset, or the panels' date format. The button stays
  insensitive without a column or an item. Save opens a `GtkFileDialog`
  (`file-list.csv`, `.tsv` or `.txt`, starting in the panel's folder when it is
  local); Copy shows the toast "Copied a list of N items". Choices are kept in
  `[file_list]` of `state.toml`. Logic and tests: `lcmd-core/src/tools/file_list.rs`;
  GUI tests `file_list_tests` (`--ignored --filter file_list`;
  `LCMD_SHOT_DIR=dir` saves light and dark screenshots of the dialog).
- **F4** where it cannot work (a server, an archive, the trash, administrator
  mode) is greyed out; the function-key button's tooltip and, on the key, a
  notice say why. In search results and other lists, where it stays enabled,
  a row that is not a local file gets the same notice.
- **F4** without an editor command opens the default application for
  `text/plain`; the toast "No default text editor is set" has the button Choose
  application (the "Open with other application…" chooser).

## Inline rename

F2 or Shift+F6 (Files > Rename, command `file.rename`) turns the Name cell of the cursor item into an
editor holding the real file name (not the Branch view path), with the base name
selected (the whole name for folders and dotfiles). It works in Full and Brief
view; in Thumbnails and Branch view both keys open the Rename dialog instead, as does
the command in any view that cannot edit in place. While an editor has focus no other panel shortcut, quick filter typing,
mark key, Tab or command-line typing reacts to keys.

- Up/Down commit a changed name and move the editor to the previous/next item
  (the `..` row is skipped; at either end the editor stays where it is).
- Enter commits and keeps the cursor on the renamed item, even if sorting moves
  it; Escape cancels and returns the focus to the list; focus loss (a click
  elsewhere) commits a changed name; an unchanged name does nothing.
- An empty name, `.`, `..` or a name with `/` or `\` keeps the editor open with an
  error style on Enter and Up/Down (a toast on focus loss).
- The rename runs as the same move job as the dialog (local and remote GIO
  locations), in the background; name conflicts raise the regular conflict
  question.
- When the job ends, the message is that of any other job ("Renamed · 1 item",
  with Undo where the journal took it; see below), also when the rename comes
  from the Properties dialog. The message of a rename replaces the one of the
  rename before, shown or waiting (`window::notice::RENAMED_NOTICE`, also for
  system notifications), so renaming with Up and Down leaves one message, whose
  Undo takes back the last rename; Ctrl+Z goes back through all. Messages of
  other jobs are not replaced. A name that was not changed starts no job and
  shows nothing.

## Windows key (Super) shortcuts

Preferences > Keyboard accepts the Windows key as a modifier next to Ctrl, Alt and
Shift: hold it with another key (Super+E, Ctrl+Super+Left) while capturing. It is
stored as `<Super>` and shown by GTK as "Super" in Preferences, menus, the
Shortcuts screen and the command palette. Pressing Super alone commits nothing.
GDK may report the key as Super, Meta or Hyper (or Super together with one of
them, depending on layout and display server); all three are one modifier, so the
saved text is always `<Super>...` (a hand-edited `<Meta>` or `<Hyper>` reads as
Super) and the window installs the matching trigger under each spelling. Meta
next to Alt (the usual X11 map) is plain Alt. The desktop environment may grab
some Super combinations (GNOME Super+E, overview keys) before the application
sees them; those cannot be used. Tests:
`windows_key_can_be_captured_saved_and_triggers_the_command` (XTEST, one process).

## Keyboard-only scenarios

With focus in a panel: use Down/Up, Home/End and Page Up/Down to move the
cursor; Enter opens an entry; clicking a name selects the row without editing
it; F2 or Shift+F6 (Rename, command `file.rename`, rebindable) edit the
cursor item's name in its row (see Inline rename below). Left and Backspace
go to the parent; Right enters the selected folder, or browses an archive
or disk image like one (never opens a file). These arrows also work in Miller columns. Brief and Thumbnails are
grids filled row by row, and the arrows move to the visual neighbour and stop at
the edges (no wrapping): Up and Down stay in the column (Down from a column
whose cell in the last row is missing goes to that row's last item), Left and
Right stay in the row. Left in the first column and Right in the last do nothing
and never change the folder (Backspace goes to the parent in every view). Text fields and
configured shortcuts retain their normal keys. Tab switches panel and focus;
Space or Insert toggles a mark and moves down. Preferences > Panels changes Space only:
"Space key" (`general.space_action`) is "Mark and size" (default) or "Size only" (Space never
touches marks and only starts a folder's size, see below), and "Space moves to the next item"
(`general.space_moves_cursor`, default on) can keep the cursor on the item for either action.
Both apply at once; Insert always marks and moves down. Shift+Up/Down toggles each row being left as the cursor moves; on the last row
(Shift+Down) or the first (Shift+Up) it toggles that row's mark and the cursor
stays, as if there were another row beyond. In Brief and Thumbnails Shift+arrows
(also Shift+Left/Right) toggle the items the cursor leaves, same rule. Shift+click
still marks an inclusive range.

Shift+Home/End/Page Up/Page Down (`LcmdWindow::mark_and_jump`,
`grid_nav::jump_range`) give a whole range the opposite of the mark of the
first item from the cursor, and move the cursor there. A jump that reaches an
end of the list includes it (Home, End, a page past it); a page within the list
marks what it leaves behind, like Shift+Up/Down, so the next one goes on from
there. Like Shift+Up/Down these keys are fixed, not configurable commands.

The cursor's background (the selection) and its focus frame always stay on the same row.
GTK's lists move the frame alone with Ctrl (or Ctrl+Shift) and a movement key; a panel
ignores these keys unless a shortcut is bound to them (`panel/key_routing.rs`).
A mark changes the row's object in place (no model change; rows follow `notify::marked`), so
GTK keeps the frame. When rows leave the model (Delete, a reload), `PanelView::render` first
gives the focus to a surviving neighbour row, then removes the rows, then selects and focuses
the new cursor row. When the
cursor's item disappears on a reload (Delete or F8 to the trash or for good, a rename,
another program), the cursor goes to the item that took its place: the next one, or the
previous one when it was the last. When several items vanish together (marked items
deleted) it goes to the first surviving item at or after the first vanished position,
else the last one before it (`ListingDelta` and `cursor_hint`/`refresh_keys` in
`model/store/`; tests `*_after_deleting_entries_puts_the_cursor_on_the_nearest_survivor`).
GUI tests: `panel/tests/cursor_focus_tests.rs` (Shift+arrows at the ends in the list, Brief,
Thumbnails and Miller views, Space without moving, Ctrl+arrows, Delete and trash).

Folder sizes: Space on a folder (not "..") additionally starts counting its total
size in the background and shows it in that row's Size column, formatted like file
sizes. While it runs the column shows the running total with an ellipsis ("1.2 MiB…");
a folder with an unreadable subfolder shows a lower bound ("≥1.2 MiB"); a folder that
cannot be listed shows "?". Space computes on every press over a folder (marking or
unmarking) but never recomputes a size that is already known or running. Insert only
marks. The "Calculate folder sizes" command (`selection.calc-folder-sizes`, Alt+Shift+Enter,
listed in the command palette) does the same for the marked folders, or for all folders
of the panel when nothing is marked. The size is the sum of the apparent sizes of all
non-folder entries below the folder, as in Properties; symbolic links are not followed,
the walk goes through the VFS (so it works in archives and on remote locations) and does
not stop at file-system boundaries or deduplicate hard links. At most three folders are
measured at a time, the rest wait; the UI is never blocked. Sizes belong to the tab and
last until it changes folder or reloads (Ctrl+R): then every size is dropped and all
queued and running work is cancelled, as when the tab or window closes. Watcher updates
keep the sizes except for a folder whose own modification time changed. The status line's
marked total ("N of M items · X") counts a marked folder by its computed size. Sorting
by size is unchanged (it uses the listed size and never moves rows by computed sizes, so
rows do not jump while sizes arrive).
Ctrl+F filters by pattern (see "Patterns" below); Ctrl+S opens the current panel's Quick filter above its
status line. Ctrl+S again, or Esc, clears and closes it.
While typing in Quick filter, Up/Down immediately move the panel selection
without leaving the editor. Enter enters the selected folder only, clearing
and closing Quick filter like Escape so all new entries are visible. Enter on
a file does nothing and retains the filter. Left/Right retain normal caret
movement. The panel keys always act on the **active panel**, wherever GTK has
put the focus: plain Left/Right also navigate when GTK focuses the
History/Places controls, a tab, the key icon or any other button, rather than
moving the focus across the window or resizing the panels, and the focus then
returns to the active panel's list. After Ctrl+T, a tab switch or a click on
the key icon (leaving administrator rights) the focus is in the active panel's
list; GTK never leaves it on the divider between the panels. Only text fields,
open menus and popovers (path completion included), dialogs, inline tool
pages, the terminal and Quick View keep their own keys (design: "Panel keys
follow the active panel" in ARCHITECTURE.md; tests:
`tools/test-in-container.sh --ignored --filter panel_keys`).
Path bar completion: typing a path lists matching folders below the entry.
Ctrl+Space or Alt+Down shows the list for the current text on demand (fixed keys
of the entry, not configurable; they insert nothing; Alt+Down is for input methods
such as Fcitx 5 that take Ctrl+Space as their switch). Up/Down highlight an item; with
an item highlighted, Tab or Left fills it into the entry (folders get a
trailing separator), keeps the caret at the end and refreshes the list for the
new prefix without navigating the panel. Enter opens the highlighted folder,
Esc closes the list first, then cancels editing. With nothing highlighted,
Left moves the caret and Tab behaves as usual. GUI test:
`path_completion_opens_on_ctrl_space_and_tab_or_left_accept_the_item`.
Enter on the path of a file opens its folder with the cursor on the file, as
"Go to file" of the search does; this includes a member of the archive on show
and the address of a file on a server that needs no login first (a connected
SFTP server, a mounted share, a configured or anonymous bucket). The text is
first taken as typed; when nothing has that name, surrounding whitespace and one
pair of quotes are dropped. A file that hidden files or a filter keep out of the
list is announced by a notice; the panel's settings are not changed. A path
where there is nothing stays marked as invalid. GUI tests:
`tools/test-in-container.sh --ignored --filter path_bar_`.
A place inside a local archive or disk image is accepted as the path bar and
Copy path show it, `archive!folder` (`/a.zip!` is its root, `/a.zip!dir/file`
goes to the file, `outer.zip!inner.zip!dir` into a nested one), also pasted from
outside the archive. A file or folder that exists under the whole text wins;
`!` and `%` in names are ordinary characters (`lcmd_core::address`).
`trash:///` (and the address of a folder in the trash) opens the trash, also on
Windows, where it is the Recycle Bin. The address of a server that GVfs has
mounted already opens it at once, without the Connect to server dialog.
While the answer for a typed address is waited for longer than a moment (a
share whose host does not answer), the entry pulses and a line below it says
"Waiting for … Press Esc to stop." Esc, in the entry or in the panel, stops
waiting and shows the panel's folder again; a late answer is ignored. The
window stays usable meanwhile. When the address is not opened, the field turns
red and the same line says why (not found, no permission, no answer, …), also
to a screen reader; it goes away when typing goes on. GUI tests:
`--filter address_tests`.
The Places menu (Alt+F1 or Ctrl+[ left, Alt+F2 or Ctrl+] right, Ctrl+D for the active
panel (command `nav.places-active`, test `ctrl_d_opens_places_of_the_active_panel`), or the folder button) is one
list of one-line rows under small dim section headings: icon, name, and the
location (path or URI, home written `~`) dim and right-aligned, middle-ellipsized
when the popup is narrow. A row has a tooltip only when it says more than the row shows (a cut-off location, a mount's path and space, why it is not available): GTK places tooltips at the pointer, over the rows below. A server mounted by GVfs shows its address, not the folder under `/run/user/…/gvfs` it is mounted at. Mounts show their free
space ("12 GiB free") instead of the path (a disc or other read-only medium shows its size), "Not available" for a drive that did
not answer, "Not mounted" for a volume that is not mounted (a plugged-in stick appears in an open menu at once; with `general.automount_removable` it is mounted when inserted, once per insertion; tests `a_plugged_in_volume_*`). The first section
(no heading) has Home, the user folders, Root and Trash; then "Bookmarks"
(with "Add current folder…"), "Devices" lists local block-device mounts
(partitions, USB drives) and "Network" lists remote ones (GIO locations plus
kernel/FUSE cifs, nfs, sshfs, davfs mounts) and ends with "Connect to server…"
as a row. On Windows "Devices" (the drives) comes first, then "Places". Pseudo and
system mounts (`/dev`, `/sys`, `/proc`, `/run`, tmpfs, overlay, snap loops,
`/boot/efi`, subvolumes of `/`) are hidden; the rules are in `src/places/mounts.rs`
(GIO's `guess_should_display` is not bound by gtk-rs). The popup is as wide as
its widest row (at least 260 px, at most 60% of the window) and as high as its
content (at most the window height minus 140 px), so an ordinary setup needs no
scrolling and leaves no empty space on the right (`fit_places_popup`).
Every time the menu opens (shortcut, click, reopen) focus is set, in the `show`
handler and with the focus ring visible, on the row that is the panel's folder
(the one with the check mark: the folder itself, else the deepest entry containing it), else on the first entry; a later rebuild
(a mount appears, a bookmark is edited) keeps the row the user has moved to.
Up/Down, Home/End and PageUp/PageDown move between entries (never stopping on a
heading), typing letters jumps to the next entry whose name starts with them
(on Windows a drive letter reaches its drive, the name starts with it), Tab
keeps focus in the list, Enter activates the focused entry for the panel the
menu belongs to, and Escape closes it and returns focus to that panel. A click
outside closes it.

The user's folders follow Home (`places/user_folders.rs`): the XDG user directories, the
known folders on Windows, each with its own icon, under the folder's name (translated
names on Windows). The home folder itself, a repeated path and a folder with a bookmark of
its own are left out. Whether a folder exists is asked on a thread per folder and
remembered (first asked when a window opens): a row is hidden only once the answer is that
there is no such folder, so one on a server that does not answer stays listed and holds up
nothing. GUI test `places_list_the_user_folders_that_exist`.

Drives (`src/places/drives.rs`, rules in `src/places/mounts.rs`): under "Devices" a volume
that GIO's volume monitor lists without a mount (can be mounted, and the
desktop would mount it or its drive is removable) is a row with the volume's
symbolic icon and the text "Not mounted"; Enter mounts it with a
`GtkMountOperation` (passphrase of an encrypted volume, polkit, "drive is busy"
questions) and shows it in the panel. Mounted drive rows have small flat Unmount and
Eject icon buttons (tooltip with the drive and the key) at the end when GIO says the mount can be unmounted or the mount, its drive
can be ejected or (a USB stick) stopped; never for system mounts (the ones
`classify` hides), so a row of `/` or `/boot` has none. The buttons are
not focus stops (Up and Down visit one stop per row); Ctrl+U and Ctrl+E (or the
Eject key) on the focused row press them. The commands "Unmount drive"
(`drive.unmount`) and "Eject drive" (`drive.eject`) in the Files menu act on
the mount the active panel shows and are greyed out in the command palette
elsewhere; they have no default shortcut. Before unmounting, lcmd moves every
tab (also background ones) and an idle embedded terminal off the drive
(`Msg::NavigateTab`, `places::fallback_after_unmount`: the nearest existing
folder above the mount point that is not only a mount container such as
`/run/media/<user>`, else home), because lcmd's own watchers would make the
drive busy. The same happens, with a notice, when a mount goes away without
lcmd's doing (`mount-pre-unmount` and `mount-removed` of the volume monitor,
connected once per window). A terminal that runs a program is not
interrupted; a notice says so. Windows has an Eject button for removable and
optical drives only (PowerShell, `Shell.Application`), no unmounted volumes.
The shell's folder cannot be read from outside there, so only an integrated
PowerShell or cmd that is idle at its prompt is moved, by what it reported
(`Terminal::leave_folders`; PowerShell also moves its process's folder, which
`Set-Location` leaves behind), and the eject waits until it did.
GUI tests use fake volumes and targets (`drives::TEST_VOLUMES`,
`TEST_TARGETS`): `places_list_an_unmounted_volume_...`,
`places_drive_rows_have_unmount_and_eject_...`,
`unmount_command_moves_panels_off_the_drive_...`.

The keyboard-focused row is also the list's selected row, so exactly one row is
highlighted, and it uses the toolkit's selected-row look, the same one the
panels' cursor row has (accent tint, in light and dark; no colour of its own in
`style.css`); hover is the subtle toolkit hover. A check mark at the row's end
("Current location" as tooltip and accessible description) shows which entry
is the folder of the panel the menu belongs to: local paths compare after
dropping trailing slashes (also against the panel folder with symlinks
resolved), remote locations by URI text, for bookmarks, Home/Root, devices and
network entries alike. If no entry is that folder but the panel is inside one,
the deepest containing entry (for instance a bookmark inside Home) gets a dim
check mark ("Contains the current location") and nothing else does; Root is
the weakest such entry. The logic
is `lcmd-core` `places::place_markers`, the rows are marked by
`mark_current_places` in `src/places/navigation/`.
Up, Down, Home and End are handled by the menu itself (`install_row_navigation`
in `src/places/navigation/`): they go straight to the next focusable row, never stop
on a heading or status line, and stop at both ends (no wrap), so Down past the
last entry keeps focus there and a single Up always moves to the previous
entry. (`GtkListBox` moves its cursor over unfocusable rows too, which made
trailing rows such as the "Network" heading and its status line invisible stops
that needed extra Up presses.)

The "Bookmarks" section of Places belongs to the user (`src/places/bookmarks.rs`,
logic in `lcmd-core` `model/places.rs`, stored as `[[places.bookmarks]]` with
`location` and `label` in the config). It follows the Home/Root rows and the
read-only GTK bookmarks and lists a local path or a remote URI per row. The
"Add current folder…" row bookmarks the folder of the panel the menu belongs
to; Ctrl+Shift+D (command `nav.bookmark-add`, "Add bookmark", rebindable in
Preferences > Keyboard) does the same for the active panel, opens Places and
puts the label in an inline editor (Enter keeps the name shown, which is the
folder's name until relabelled; Escape keeps the default). On a bookmark row
F2 or the pencil button edits the label inline (Enter saves, Escape cancels
and keeps the menu open, an empty label restores the default name); Delete or
the trash button removes it at once, with Undo; Ctrl+Up/Ctrl+Down reorder. The buttons
appear on hover or focus and are not focus stops. Enter or a click opens the
bookmark in the menu's panel. A local folder that is gone, or a remote location
that cannot be queried, is dimmed (checked off the main thread); opening a
missing local folder shows an error toast instead of navigating, and a dimmed
remote bookmark is still tried. Preferences > Places lists the bookmarks with
a label field (Enter or leaving the field saves), move up/down, remove and a
form to add a path or URI. Saved network locations (`[[network.locations]]`)
are listed under the "Network" heading instead (activating one connects with
its saved login) and are managed in their own window (below).
Removing entries of the settings (`window/removal.rs`, core
`config/removal.rs`): every removal of a bookmark, colour rule, launch rule,
saved pattern, toolbar button, set of shortcuts, user command, custom view,
custom column, rename preset or script, or network location without a saved
password happens at once. An `adw::Toast` of high priority names the entry and
has "Undo", for 10 seconds; one is shown per window at a time, the newest
removal first, and the one before follows it. It is shown where the removal
happened (the Places or Saved popover, the dialog, the Preferences page, the
Multi-rename window) and moves to the window when that closes. Narrower than 500
pixels its title wraps. The focus goes to the next entry, or to the button that
adds one. The command Undo (`edit.undo`, Ctrl+Z, also in the menu and the
palette) takes back the newest removal in the main window, unless the undo
journal got a newer entry since: then that file operation is undone first, and
the removal by the next Undo. While the removal is next, the command is enabled
and its menu item reads "Undo". In Preferences, the Places and Saved popovers
and the two dialogs, where the key does not reach file operations, it takes back
the removal; in Multi-rename a batch renamed after the removal is undone first.
A text field keeps its own Ctrl+Z. The button of the toast always takes back the
removal it names. Undo puts back that entry
alone, at its old index, with the shortcut, the columns of views and the view of
tabs that the removal changed; a name, id or key taken meanwhile is left alone
and a second toast says what differs.

Filter indicator: while the pattern filter (Ctrl+F) or the quick filter narrows a
panel, an accent-coloured chip ("Filter: *.rs", "Filter: *.rs · main" with both)
appears in its own row above the Quick filter bar and status line, and the status
line reads "(N of M shown, filtered)" instead of "(N shown)". The label is
ellipsized (tooltip: full pattern and quick-filter mode); an invalid regular
expression or a match-all pattern (empty or `*`) is not a filter. Clicking the label
re-opens the filter (the Quick filter entry when its text is what narrows the list,
otherwise the pattern dialog); the x button, or the "Clear filter" command (command
palette, no default key), clears both filters and returns focus to the list. Escape in
the Quick filter entry works as before. Neither filter is cleared by navigating, so
the chip stays: the quick filter belongs to the panel (all its tabs, new tabs
inherit it), the pattern filter to the tab, and the chip follows the active tab.
The hidden-files toggle is not a filter and has no chip. The GUI test runs in its own
process: `lcmd filter_indicator_tests::filter_chip_follows_quick_and_pattern_filters
--ignored --exact` from `crates/lcmd-app` (real XTEST keys and pointer click via
`tests/send_click_x11.py`).
The Panels preferences choose case-insensitive starts-with, ends-with, contains
or regular-expression matching; invalid expressions are displayed in the bar
and leave the listing unfiltered. Each panel keeps its own filter across tabs,
including Full, Brief and Thumbnails. Typing outside the bar still searches
names. Ctrl+B opens Branch view; Ctrl+Shift+F2 opens thumbnails. F9 opens the main menu with
keyboard focus, including when the toolbar is hidden; F10 does nothing unless assigned. Test menus, settings, dialogs, file
operations and screen-reader output manually as well: the layout smoke only
covers Down, Tab in both directions and browsing to the last thumbnail.

Ignored GUI tests (each in its own process, see `src/places/tests/places_tests.rs`):
`places_keyboard_stops_at_the_last_item_without_a_phantom` (Down far past the
end, then one Up, Up past the first row, Home/End, one stop per row) and
`places_focused_row_is_the_selected_row_like_the_panel_cursor` and
`places_mark_the_panels_location_and_its_containing_entry` (highlight follows
focus; markers for Alt+F1/Alt+F2, subfolders, Root),
`bookmarks_add_rename_delete_and_open_from_places` (Ctrl+Shift+D, rename with F2,
Escape, delete with confirmation, dimmed missing folder, opening a bookmark);
`preferences_bookmark_editor_adds_renames_reorders_and_removes` covers
Preferences > Places.

## Reproducible smoke

The shortcut regressions (live menu accelerators and keymap edits, Places
overrides, and the settings self-test that captures F12 and refuses F6/F9):

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd menu_accels_and_shortcuts_follow_live_keymap_changes \
  -- --ignored --test-threads=1
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GSK_RENDERER=cairo xvfb-run -a \
  target/debug/lcmd --self-test --scenario settings --config-dir "$(mktemp -d)"
```

After `cargo build -p lcmd-app`, the focused Quick filter interaction test runs
with isolated configuration and a configured shortcut:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo \
  xvfb-run -a python3 crates/lcmd-app/tests/quick_filter_smoke_x11.py
```

Set `LCMD_QUICK_FILTER_TEST_SHORTCUT=s` to exercise the default Ctrl+S instead.

The arrow-navigation regression uses real X11 keys, isolated configuration and
fake file handlers to check all panel views, editing, modifiers and shortcut
precedence without opening external applications:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo \
  xvfb-run -a python3 crates/lcmd-app/tests/arrow_navigation_smoke_x11.py
```

The focused panel-menu test covers inactive-side effects, per-tab checks, sort
direction toggling, pinned versus active-panel quick view, menu rebuilding and
explicit/responsive orientation labels:

```sh
mkdir -p target/panel-menu-isolated-config
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo \
  XDG_CONFIG_HOME="$PWD/target/panel-menu-isolated-config" xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd panel_menus_target_tabs_and_track_actual_orientation \
  -- --ignored --test-threads=1
```

The command-line regression also checks focus after commands: by default it
returns to the active panel's list after a command and a successful `cd`, the
keep setting leaves it in the entry, and a failed `cd` always keeps it there:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd command_line_shell_and_panels_stay_in_sync \
  -- --ignored --test-threads=1
```

The layout-density regression switches a live window to Compact and back and
checks that list rows, the panel toolbar, the status line and the header bar
shrink and are then restored exactly:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd compact_layout_density -- --ignored --test-threads=1
```

Synchronize folders layout (`ui/sync.blp`, the sibling of the search
window). On top the two folder fields (folder button inside each, swap button
between them), below them **Options** (a popover: compare by, date tolerance,
mask, recursive, hidden files, follow links), chips for the options that differ
from their defaults (each removes itself) and **Compare**, which turns into
**Stop** while comparing, with a progress line. Then the "Show" filter with a
count per status and a name filter (typing in the list starts it). The results
are a `GtkColumnView`: Name (icon, relative path), Left size, Left date, Action,
Right size, Right date, Status; columns sort and resize, the newer side is bold.
The action cell is one button that cycles Copy →, ← Copy and Skip (only the
valid ones) and never reaches a deletion or a replacement; where there is
nothing to cycle it opens the context menu. Under the list are Copy →, ← Copy,
Skip and a menu (Delete left, Delete right, Default action, Compare side by
side, Copy path) for the selection, and at the bottom the summary and
**Synchronize**. Empty states cover "not compared yet", "The folders are the
same", "nothing matches" and errors. Below 960 px the dates are hidden (they
are in the size tooltips), below 720 px the folder fields stack and below
560 px the sizes are hidden too.

Compare first connects the server of a typed folder that is not connected
(`sync_window/connect.rs`, the saved location's login when there is one), with
"Connecting…" in the status line and Compare insensitive meanwhile; a failure is
the status line's error.

"Date and size", the default of "Compare by" (`CompareBy::Date`), calls two files
the same only when their times are within the tolerance and their sizes do not
differ. Other times: the newer one is copied. Equal times and other sizes:
Different, with Skip planned, as for files that differ by "Size" or "Content"
with equal times. An unknown size is no difference; the look before each copy
follows the same rule.

On a side that is FAT or exFAT (a mounted volume, or a FAT disk image;
`FsInfo::has_fat_dates`), a time that is midnight of 1980-01-01 in some time zone
(`fat_floor`) is the same as any earlier time on the other side, as FAT could
not store that one. This holds for "Date and size", for which side is newer and
for Compare folders.

Where a side ignores case, names that differ only in case are one row with both
spellings (`A.txt ↔ a.txt`; a screen reader reads which is on which side).
Copying gives the destination the source's spelling (tooltips say so); a Same
pair chosen for copying is only renamed and reads "Rename →". Names a side cannot hold beside the
pair have the status "Name clash": Skip, a warning icon, the reason in the
tooltips, and a count in the summary. No question is asked about them. Rows are
in the natural order of the panels.

Keys: focus starts in the left folder, Enter in a field compares, Down moves
into the list. Esc goes one step back: stop a running comparison, else clear
the name filter, else leave. Every key is a command with a configurable
shortcut (ids `sync.*`, matched in `sync_window/keys.rs`, listed in the
keyboard shortcuts dialog): Alt+C compare, Alt+Y synchronize, Ctrl+U swap
folders, Alt+L and Alt+R focus a folder, Alt+O options, Alt+S "Show", Alt+F
name filter, Ctrl+T cycle the action. The list commands are below.

The window's keys act only while it is open, when no panel command does, so
they are a group of their own (`command_surfaces::shortcut_scope`): several are
panel keys too (Ctrl+U swaps, Alt+Left deletes on the left), and the shortcut
editor refuses a key only when a command of the same group has it.

Synchronize folders has a "Follow symbolic links" switch in Options (off by default;
its state is remembered in `file_ops.sync_follow_links` of the config). Off, a
link is compared and synced as a link: two links are Same when their target text
is equal and Different otherwise, a link against a file or folder is a Type
mismatch (the tooltip of the status says which side is what), copying recreates
the link with the same target and never copies what it points to, and a link to
a folder is never entered. Dangling links work the same way. On, a local link
is resolved to its target: a file link is compared by content, size or time like
a file, a folder link is recursed into, and copying copies the content. Links
shown this way, and links compared as links, carry a link icon in the row; the
size column shows `→ target` (or `→ target (broken)`) for links compared as links
and `size (link)` for followed ones. Following tracks the (device, inode) of the
folders being walked and keeps a link back to one of them (`a → ..`) as a
link instead of entering it, stops 64 levels deep, and keeps dangling links as
links. Deleting through a followed link (a folder link, or anything below one)
is refused when planning, so it cannot remove the target's files. Only local
trees can be resolved: for SFTP/GIO locations links are compared as links
whenever the backend reports them and are never followed. The GUI test
`sync_window::tests::follow_links_option_changes_the_results` toggles the option
(set `LCMD_SHOT_DIR` to also save screenshots of both modes):

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd follow_links_option_changes_the_results -- --ignored --exact --test-threads=1
```

Synchronize folders results are multi-selectable. Click selects one row,
Ctrl+click toggles a row, Shift+click selects a range; Up/Down move, Shift+arrows
extend, Space (or Ctrl+Space) toggles the focused row. The selection only picks
the rows a command applies to: a row's planned action is independent of it, and
the Synchronize button still runs the planned actions of all rows (not just the
selected ones). The summary shows `N selected`, and after a command
`applied to N of M`. Right click (or the Menu key / Shift+F10) opens a context
menu; right clicking an unselected row selects only that row first. Menu:
Copy →, Copy ←, Delete left, Delete right, Skip (do nothing) and Default action
(the engine's suggestion) apply to the selected rows where the action is valid,
using the same rules as the action cell (for example Copy → is not valid for
a row that exists only on the right, and copying is not valid for a type
mismatch); an item is disabled when no selected row allows it. Selection: Select
all, Select none, Invert selection, Select by status (Only left, Only right, Left
newer, Right newer, Different, Type mismatch, Same; replaces the selection) and
Select by action (Copy →, Copy ←, Deletions, Skip), plus Copy path (Ctrl+Shift+C; the relative
paths, one per line). Selection commands act on the rows shown by the "Show"
filter only: changing the filter keeps the selection of rows that stay visible and
drops hidden rows from it. Shortcuts in the window (ignored while a text field
has focus): Ctrl+A / Num+ select all, Ctrl+Shift+A / Num- select none, Ctrl+I /
Num* invert, Ctrl+Right Copy →, Ctrl+Left Copy ←, Alt+Left Delete left, Alt+Right
Delete right, Ctrl+0 Skip, Ctrl+D Default action. All of them can be changed in
the keyboard shortcuts. Deletions are only in the menus and behind their keys.
Tests: the pure rules are unit
tests in `lcmd-core` (`sync::tests::apply_action_*`); the GUI test
`sync_window::tests::selection_and_context_menu_actions` drives the menu actions
(set `LCMD_SHOT_DIR` for screenshots) and
`selection_with_real_pointer_and_keys` sends real clicks
(`crates/lcmd-app/tests/sync_selection_x11.py`) and keys (`send_keys_x11.py`),
which it runs itself; `keyboard_only_flow_in_both_modes` goes from setup to
Synchronize with real keys only.

Compare side by side (Synchronize folders). With a row focused, Enter, a
double click, F3 or the context menu item "Compare side by side" opens the two
files in a compare view that replaces the list inside the same window (Esc, or
the Back button, returns to the list with the focus on the same row; an
in-window page keeps the list one key away, which "next file" relies on, and
matches how the F3 viewer opens inside the main window). Ctrl+D stays "Default
action" in the list. It is offered for a plain file on both sides; a row that
exists on one side only (the list's copy and delete actions are for those) or a
type mismatch only says so next to the Compare button. It needs a finished
comparison (the list's options are what the row is compared with again after
saving). Rows with status Same can be opened too.

Compare by content (Commands > Compare by content, `file.compare`, no default
key; also in the context menu of a file when the selection fits) opens the same
compare view for one pair of files, without a list: `sync_window/pair.rs` builds
the Synchronize window's UI file, puts the pair in as the only row and shows the
compare page only. The Back button, the file-stepping buttons and their
separators are hidden; Esc (and the in-window back button) close the page or the
window after asking "Save changes?" like the list version. It uses the page id
`compare-files` and the setting `tool_windows.sync`. The pair comes from
`lcmd_core::quick_compare::pick_pair` (two marked files; one file per panel;
the cursor file and the file of the same name in the other folder). GUI tests:
`tools/test-in-container.sh --ignored --filter compare_commands_tests`
(`LCMD_SHOT_DIR` for screenshots).

Compare folders (`panel.compare-dirs`, Shift+F2) marks the differing
entries of both listings through `Msg::SetMarks`; the matching is
`lcmd_core::quick_compare::compare_listings` (table-driven unit tests). The policy
action `compare-dirs` greys it out (with the reason as toast on the key) when
either panel shows a virtual listing (search results, branch view, usage view).
Only the two folders are compared. Without a difference the toast says "No
differences in this folder" (and, when either shows subfolders, that they were
not compared) and has a "Synchronize…" button, which activates
`win.synchronize`.

- Text files (valid UTF-8, no NUL byte; up to 16 MiB, larger text files are not
  compared) show as two panes with line numbers, changed hunks coloured (left
  only red, right only green, changed blue) and, inside a changed line, the
  changed characters marked (red on the left, green on the right; lines that
  share less than a third of their characters, or longer than 2000 characters,
  only get the line colour). The shorter side of a hunk gets grey filler rows so
  hunks line up, and both panes, their gutters and horizontal scrolling move
  together. The current change has a stronger colour; the status line says
  "Change N of M". The diff matches lines without their line terminator, so CRLF
  against LF is not a change (the status line says when only line endings or the
  final newline differ) and copying a change brings the source's endings.
- Keys (local to the window, also shown in the button tooltips): F7 or Alt+Down
  next change, Shift+F7 or Alt+Up previous change (both wrap around);
  Ctrl+Alt+Down or Alt+Page Down next file with differences, Ctrl+Alt+Up or Alt+Page
  Up previous one (rows shown by the "Show" filter, files on both sides and not
  Same; files whose content turns out identical are skipped; the buttons are
  disabled and the status says so at the ends); Alt+Right copies the current
  change from left to right, Alt+Left from right to left (a change that exists
  on one side only is inserted or deleted on the other); Ctrl+Z undoes the last
  copy (50 steps); Ctrl+S saves; Ctrl+H toggles hex/ASCII; Esc goes back. These
  are not in the command registry, so they are not rebindable.
- Edits stay in memory. Save writes each modified side to a temporary file next
  to it, gives it the old permissions, flushes and renames it over the file (a
  symbolic link keeps pointing at its target), and refuses with a message when
  the file changed on disk since it was loaded. Leaving (Esc, Back, next or
  previous file, closing the window) with unsaved changes asks Save / Discard /
  Cancel. After saving, the list row is compared again (status, sizes, planned
  action, and its visibility under the filter) with the options of the last
  comparison; with "Date and size" a just-saved side counts as newer. Only
  local files can be saved: sides inside archives or on remote locations, and
  read-only files, are shown read-only (their copy button is disabled and says
  why).
- If either side is binary (a NUL byte, or not valid UTF-8) the view is a
  read-only hex diff: only the 8-byte rows that contain a difference are
  listed (offset in the gutter, hex bytes and an ASCII column), differing bytes
  are highlighted on both sides, a size difference marks the longer file's
  tail, and F7 / Shift+F7 (or Alt+Down/Up) walk the differences. Ctrl+H or the
  ASCII button shows only the ASCII column. There are no copy, undo or save
  controls. Only the first 16 MiB of each file are compared and at most 5000
  differing rows are shown; the status line says when that applies.
- Algorithm: `lcmd_core::diff` implements Myers' O(ND) difference algorithm in
  linear space (middle snake, divide and conquer) after trimming the common
  prefix and suffix, on lines mapped to integer ids. Each search is bounded to
  4000 edits; a sub-range that needs more is reported as one replaced block
  instead of being minimised, so very different files stay fast (a 200k line
  file with a few edits, or 20k completely different lines, take well under a
  second). Characters inside changed lines use the same engine. Applying a hunk
  and the binary byte-run diff are pure functions with unit tests
  (`cargo test -p lcmd-core diff::`).
- Tests: unit tests in `lcmd-core` (`diff::`, `save::`, `sync::tests::recompare_*`);
  the ignored GUI test `sync_window::tests::compare_view_text_binary_and_navigation_with_real_keys`
  presses the keys above with XTEST (it runs `tests/send_keys_x11.py`): open a
  text row, navigate changes, copy, undo, the Save/Discard/Cancel prompt, save
  (content and permissions on disk, the row turns Same), next file, a binary
  row (no copy/save controls, hex and ASCII), Esc back with the focus restored,
  the context menu action and a double click. Set `LCMD_SHOT_DIR` for
  screenshots. Run it like the other GUI tests, inside Xvfb:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd compare_view_text_binary -- --ignored --exact --test-threads=1
```

The Branch view regression presses Ctrl+B on a tree with `chmod 000` and
read-only (no execute) folders, broken and looping symlinks, a FIFO and a symlink
leading outside; it checks the readable files, the "2 folders skipped" status,
no error toast, that Ctrl+B leaves the view, that a slow scan streams
("scanning…") and is cancelled promptly when left, and that search results are
refused:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a \
  cargo test -p lcmd-app --bin lcmd ctrl_b_lists_readable_files -- --ignored --test-threads=1
```

The layout regression checks header geometry at wide and narrow widths, retained
window title, toolbar visibility and real X11 menu-key and arrow-key navigation
with the toolbar hidden. The script creates isolated configuration folders:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo \
  dbus-run-session -- xvfb-run -a python3 crates/lcmd-app/tests/layout_smoke_x11.py
# LCMD_LAYOUT_MENU_KEY selects another menu key if the keymap assigns one.
```

After building, run the keyboard and mouse marking regression in isolated X11:

```sh
env -u WAYLAND_DISPLAY GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo xvfb-run -a python3 crates/lcmd-app/tests/marking_smoke_x11.py
```

The operations self-test creates temporary source/target fixtures when both
`--left` and `--right` are omitted. These automatic runs do not save session
changes, so temporary locations cannot replace normal saved tabs or histories.
After building, verify session preservation and rename commit/cancel behavior:

```sh
xvfb-run -a python3 crates/lcmd-app/tests/operations_session_smoke_x11.py
```

Build first, then run on X11 (Xvfb and XTest are supported):

```sh
cargo build -p lcmd-app
dbus-run-session -- xvfb-run -a env GSK_RENDERER=cairo \
  LCMD_THUMBNAIL_THEME=light LCMD_THUMBNAIL_A11Y=1 \
  /usr/bin/python3 crates/lcmd-app/tests/thumbnail_smoke_x11.py
```

The optional AT-SPI audit needs Python GI/Atspi and the AT-SPI registry daemon.
It checks names of visible main-window push/toggle buttons and verifies focus;
dialogs and contrast are covered by the accessibility audit below. The script creates 50
small PNGs, drives the application with real X11 keys, reports the cache count
at three seconds, checks all 50 cache keys at exit, and checks responsiveness
through its navigation sequence. The three-second count is an observation while
scrolling, not a promise for larger images, slow storage or unvisited items.
For dark use `LCMD_THUMBNAIL_THEME=dark`; for high contrast use
`ADW_DEBUG_HIGH_CONTRAST=1 GTK_THEME=HighContrast`. Use `GDK_SCALE=2` and a
large Xvfb screen for HiDPI, or `GDK_DPI_SCALE=1.5` for enlarged text. Set
`LCMD_THUMBNAIL_X11_SCREENSHOT=/absolute/path.png` to save a window capture
(requires ImageMagick `import`). Inspect captures and run a screen reader or
GTK inspector on the target desktop for broader accessibility validation.

### Accessibility audit (dialogs, tool windows, contrast)

Three layers, all headless:

- **GTK-side audit** (`a11y/a11y_audit.rs`, driven by `a11y/tests/a11y_tests.rs`). Every dialog,
  tool window and inline page (copy, move, delete, pack, unpack, split,
  checksums, links, Preferences and its sub-dialogs, search, synchronize,
  multi-rename, viewer, properties, Open with, conflict and error dialogs,
  network and cloud forms, shortcuts, help, about, command palette, ...) is
  opened in a real window and walked. It reports a widget that can take the
  focus but has no accessible name, an entry, drop-down, switch, scale, spin
  button or text view without its own label (a tooltip or placeholder does not
  name a drop-down or an entry for a screen reader), a list without a name, an
  image that carries information but has no name, a dialog without a title, a
  control a keyboard cannot reach and a Tab that leaves a modal dialog.
  `a11y_audit_detects_missing_names_and_labels` proves the audit finds
  defects. The tests need GTK's test accessibility backend, which the script
  turns on for names containing `a11y_audit`:

  ```sh
  tools/test-in-container.sh --ignored --filter a11y_audit
  tools/test-in-container.sh --minimum --ignored --filter a11y_audit   # Debian 13, GTK 4.18
  ```

  New dialogs are covered by adding a `scenario("name", |h| h.action("..."))`
  to the matching test in `a11y/tests/a11y_tests.rs`. Name controls with
  `crate::a11y::label`/`labelled_by`/`name_list`, and mark purely decorative
  widgets with `crate::a11y::hide` (the audit reads the `a11y-hidden` class
  that `hide` adds; GTK cannot read a hidden state back).
- **Contrast audit** (`appearance/tests/contrast_tests.rs`: `contrast_audit_light`, `_dark`,
  `_high_contrast_light`, `_high_contrast_dark`; the high-contrast ones run with
  `ADW_DEBUG_HIGH_CONTRAST=1`). Every colour lcmd adds to libadwaita (marks,
  Git column, dimmed rows, entry colours, Rhai syntax colours, filter chip,
  active panel border, usage bars, duplicate shading, compare and
  synchronization diff colours) is resolved from the Adwaita named colours and
  checked against WCAG 2.x: 4.5:1 for text, 3:1 for boundaries and icons. The
  terminal palette is listed for information only. Run with
  `LCMD_CONTRAST_SHOW=1 tools/test-in-container.sh --ignored --filter contrast_audit`
  to print the table (mode, element, ratio). New colours in `style.css` or in
  code go into the test with the element they sit on.
- **AT-SPI and real keys** (`crates/lcmd-app/tests/a11y_audit_x11.py`): runs the
  binary with the real accessibility bus, lists the controls a screen reader
  sees without a name in the main window and in the copy, new folder and
  command palette dialogs, and presses Tab with XTEST keys to check that the
  focus moves through named controls (Tab in the panels switches panels, so
  only the dialogs are walked). It also checks that the copy dialog's mask hint
  describes its field, and that the "already exists" question keeps the focus
  and has one stop per file row:

  ```sh
  cargo build -p lcmd-app
  dbus-run-session -- xvfb-run -a env GSK_RENDERER=cairo \
    python3 crates/lcmd-app/tests/a11y_audit_x11.py
  ```

Not covered by the audits: how a screen reader phrases and orders things.
Check that by hand with Orca in a GNOME session.

Miller columns (`panel/miller.rs`): inside the Full page of the panel's list
stack the real name-only `ColumnView` sits between two read-only side lists
(parent folder, preview) that never take focus. Their listings come from the
VFS registry on `gio::spawn_blocking`, are bounded (3000 entries read, 200
previewed), cancelled and generation-checked when the cursor moves on, and a
folder is previewed only after the cursor rested on it for 150 ms. The parent
column shows one level; it is hidden where there is no parent (filesystem
root, virtual locations). GUI tests: `tools/test-in-container.sh --ignored
--filter miller`; screenshots: `--scenario miller`.

For the synthetic large-list test, run each mode in a separate process:

```sh
for mode in full brief thumbnails; do
  GTK_A11Y=none GSK_RENDERER=cairo LCMD_SCROLL_MODE="$mode" xvfb-run -a \
    cargo test -p lcmd-app --bin lcmd scroll_100k_smoke -- \
    --ignored --nocapture --test-threads=1
done
```

This checks scrolling, an end jump, and viewport-sized allocation for 100,000
synthetic entries. It excludes filesystem I/O and image decoding. For frame
statistics, allocations per frame and the times of loading, sorting, filtering
and marking a real folder of 100,000 files, use `tools/scroll-perf.sh` (the
`scroll-perf` scenario); see [PERFORMANCE.md](PERFORMANCE.md).

## Patterns: select, unselect and filter

Num + (Select), Num − (Unselect) and Ctrl+F (Filter) open one pattern dialog
(Enter applies, Escape cancels). It has a pattern entry, a Glob/Regex switch, a
"Case sensitive" check (on by default), and a live line "Matches N of M entries"
for the current listing. An invalid regular expression turns the entry red, shows
the error under it and disables the default button, so Enter does nothing until
it is fixed.

- Select and Unselect have a "More conditions" section (Alt+M) besides the
  name pattern: size at least / at most (a number with an optional K, M, G or T,
  powers of 1024: `500`, `10 KiB`, `1.5M`), modified after / before (`YYYY-MM-DD`,
  whole days in UTC, like the search), in the last N days, and Hidden, Read-only,
  Executable, Symbolic link (Any, Yes, No) and Type (files and folders, files
  only, folders only). Every condition that is set must hold together with the
  name pattern, and the "Matches N of M entries" line counts with them. A folder
  matches a size condition only after its size has been calculated (Space or
  "Calculate folder sizes"; a folder whose size is only a lower bound does not
  count), and an entry without a modification time never matches a date. The
  last conditions are remembered in `[mark_conditions]` of `state.toml`; the section
  opens by itself when one is set, and "Reset conditions" clears them. Enter
  applies as before. The Filter dialog has no conditions. Logic and tests:
  `lcmd-core/src/tools/mark_conditions.rs`, `Msg::MarkMatching`; GUI test
  `mark_conditions_tests` (`--ignored --filter mark_conditions`).
- Glob: `*`, `?`, character classes `[abc]`, `[a-z]`, `[!x]`; several masks are
  separated by `;`, `|mask` excludes, and a trailing `regex:<expression>` part is a
  regular expression (the old inline syntax still works and may contain `;`).
- Regex: the whole entry is one regular expression (Rust `regex` syntax)
  matched anywhere in the file name; anchor with `^`/`$`.
- Case-insensitive patterns are stored with a leading `(?i)` in the filter text
  kept in the session; the dialog shows them as the unchecked case option.
- Recent patterns: Down in the entry (or the clock button) opens the list; Down/Up
  move, Enter picks, Delete removes the highlighted entry, "Clear recent patterns"
  empties it. The 20 most recent distinct patterns (text, kind, case) are shared by
  select, unselect and filter and stored in `session.toml` under
  `[dialog_histories]` (`patterns`), not in the config. The older plain-text
  `masks` history is read once and converted.
- Saved patterns: the "Saved" button lists named patterns (Enter picks, F2 edits,
  Delete deletes; the pencil and trash buttons do the same). "Save..." asks for a
  name for the current pattern (Enter saves; an existing name or the edited entry
  is replaced). They are stored in the config as `[[patterns.saved]]` with
  `name`, `kind` ("glob" or "regex"), `text` and `case_sensitive`, with four
  starter patterns (Images, Archives, Source code, Documents) that may be edited
  or deleted. Preferences > Panels and layout > "Saved patterns" edits the same
  list (add, edit, remove, move up/down).
- Filter opens with the panel's current filter; the filter is remembered with the
  tab in the session, including its kind and case option.

The GUI test runs in its own process on an isolated X11 display:
`lcmd --ignored --exact pattern_tests::pattern_dialog_regex_recents_saved_patterns_and_filter`
(and `pattern_tests::preferences_edit_saved_patterns`) from `crates/lcmd-app`.

## Unpack dialog: a folder for each archive

Below the destination of Unpack (Alt+F9) is a check button, "Put each archive in
its own folder" ("Put the contents in a folder of its own" for one archive), and
a dimmed line that says where the files go, updated as the folder is typed and
the button toggled: the folder itself; with the option, the folder of the one
archive, or "For example {folder}, and N more folders". The line is the button's
accessible description. Neither is shown for members unpacked from inside an
archive. The choice is saved on Unpack (`file_ops.unpack_own_folder` in
`state.toml`). The names come from `lcmd_core::ops::archive::unpack_folders`
(decided once, before the jobs start). After the jobs, "Show" leads to the
destination; with one archive the cursor goes to its new folder, also in a panel
that already shows the destination, without changing the active panel.

GUI tests: `--filter unpack_folders` (with `LCMD_SHOT_DIR`: light, dark and
360 px screenshots).

### The end of an unpack of several archives

The jobs of one Unpack of two or more archives (`operations/unpack_batch.rs`) give
no notices of their own. When the last one ends there is one, "Unpacked {count}
archives" (or "No archives were unpacked") followed by how many were incomplete,
failed, left out (not unpacked at all, as with no password given) or cancelled.
Its "Show" leads to the destination, or, with anything of those, opens the
"Failed and skipped items" dialog with a heading per archive; "Show last
problems" keeps it as one report. One archive keeps the notice of a single job.

GUI tests: `--filter unpack_batch`.

## History field (Copy, Move, Unpack and Pack)

The target of Copy and Move, the folder of Unpack and the archive path of Pack
are a history entry (`dialogs/history_entry.rs`): an entry with a down-arrow
button joined to it (`.linked`). The button, Alt+Down or F4 open a popover as
wide as the entry with a `ListView` of earlier entries (20 at most, most
recent first, kept in the session as `dialog_histories.copy_targets`,
`unpack_targets` and `pack_targets`). The list never takes the keyboard focus,
so typing goes on in the entry and narrows the list to the rows that contain
the text. Up/Down choose a row, Enter puts it into the entry and closes the
list (it does not start the operation), Escape closes only the list, F4 or
Alt+Up close it too; Enter with no row chosen closes the list and is the
dialog's Enter. A click on a row picks it; a click elsewhere or Tab closes
the list. The button is insensitive, with a tooltip, while the history is
empty. The entry has the combo box role and reports `expanded`. The same widget with
entries from the caller (`HistoryEntry::suggestions`, the suggestions of a
plugin's form) also opens the list on typing. Not used:
`GtkComboBoxText` with an entry and `GtkEntryCompletion` (deprecated). GUI
tests: `tools/test-in-container.sh --ignored --filter history_entry`.
Light and dark screenshots: `LCMD_SHOT_DIR=DIR tools/test-in-container.sh
--ignored --filter history_entry_tests::copy`.

## Name mask in the Copy and Move target

When the last part of the target contains `*` or `?` (`/backup/*.bak`), the
dialog sends the folder part as the target and the rest as
`CopyOptions::rename_mask`; core (`fileops/ops/name_mask.rs`,
`apply_name_mask`) makes each marked item's name: the mask is split at its
first dot that is not at position 0 (`*.*.orig` gives `a.txt.orig`, `.*` gives
`.a.txt`; table in the [guide](guide/files.md#renaming-with-a-mask)). A hint under the field says
so (`transfer-target-hint`). The folder part must exist (checked while typing
for local folders): otherwise `transfer-target-error` shows the reason, the
field gets the error style and Copy, Move and Queue are insensitive. GUI
tests: `tools/test-in-container.sh --ignored --filter rename_mask`
(`LCMD_SHOT_DIR=DIR` with `rename_mask_screenshots` saves light and dark
screenshots; the scenario `copy-dialog-mask-error` with `--screenshot` shows
the error).

## Pack dialog

Alt+F5 (Pack) opens an in-window dialog: archive path, format, then an options
area that changes with the format. Enter packs, Esc cancels, Tab walks the fields
top to bottom. Only options the format really supports are shown:

| Format | Options |
| --- | --- |
| ZIP | level 0-9 (Store, Fastest, Normal, Maximum, Custom); encryption None / ZipCrypto (weak, warned) / AES-256 |
| 7z (needs `7z`) | level 0-9; solid; multithreading; split into volumes; AES-256; encrypt file names |
| tar.gz / tar.bz2 | level 1-9 |
| tar.xz | level 0-9 and Extreme |
| tar.zst | level 1-22 |
| tar | none |
| Archive types of [plugins](PLUGINS.md) that can create | what the manifest says: a level without presets; "With a password" |

The path and the format never disagree unseen. A typed ending of a format in the
list (`PackType::named_by`, with `.tgz`, `.tbz2`, `.txz`, `.tzst`) chooses it, and
choosing another replaces the ending. With another ending a line says what the
file will be called, with the check button "Keep the name as typed"
(`pack-row-name`). The dialog is as high as the fields it shows: it takes its
natural height again when they change.

Encrypted archives show Password and Confirm (with a show/hide icon). Packing is
refused, with an inline message, for an empty password, a mismatch, or an existing
destination. Zip archives, encrypted or not, are written by lcmd itself; all 7z
archives by the external `7z`, which receives the password on standard input. The last format and per-format
options are kept in `[pack]` in the config; passwords never are. The GUI test is
`pack_tests::pack_dialog_options_follow_the_format_and_pack_an_encrypted_zip`
(ignored, X11 only; set `LCMD_SHOT_DIR` for one screenshot per format), with
the others of `--filter pack_tests`. The types of
plugins follow the built-in ones, under the name and with the first suffix of the manifest; they
are remembered in the same way, and while the plugin is off the dialog starts with ZIP
(`writing_tests::the_pack_dialog_offers_the_types_of_plugins`).

## Checksums

Commands `file.checksum-create` (action `checksum-create`) and
`file.checksum-verify` (`checksum-verify`): Files menu, command palette,
configurable shortcuts (none by default). Code: `lcmd-app/src/operations/checksum_dialog.rs`
(dialog and results), core `lcmd-core/src/fileops/checksum.rs` (hashing, formats, the two
jobs).

* Create: the dialog has Algorithm, "One file for all selected files" with a
  name (`<file>.sha256` for one selected item, otherwise `<folder>.sha256`; it
  follows the algorithm until edited) or "One file for each file", and the
  location (this folder, or the other panel's when this one is read-only; the
  option that cannot be used is insensitive). A name with a folder is refused
  inline. The job writes only at the end for the single file, so cancelling
  leaves nothing. The cursor goes to the new file.
* Verify: only checksum file names are accepted (`*.sha256`, `*.sha1`,
  `*.sha512`, `*.md5`, `*.b3`, `*.<algo>sum`, `SHA256SUMS`, `MD5SUMS` ...);
  with none selected a toast says so. The context menu shows "Verify
  checksums…" for those names only; Enter on them opens them as before. The
  results dialog (list rows: Failed in `error`, Missing and the rest in
  `warning`, OK in `success` colour, tooltip with expected and actual digest)
  has "Only problems", "Select failed files" (shows the folder and marks the
  failed files there) and Close (default).
* Both are refused with a toast naming the reason where the policy says so
  (no readable source; no writable folder in either panel).

GUI tests (ignored, X11 only; `LCMD_SHOT_DIR` saves screenshots):
`checksum_tests::create_dialog_writes_a_checksum_file`,
`checksum_tests::verify_shows_ok_and_failed_counts_and_selects_failures`,
`checksum_tests::context_menu_offers_verification_for_checksum_files_only`.

## Split and combine

Commands `file.split` (action `split`) and `file.combine` (`combine`), category
"File operations": Files menu, command palette, context menu (Split for a file,
Combine for a part `*.NNN` or a `*.crc` file), configurable shortcuts (none by
default). Code: `lcmd-app/src/operations/split_dialog.rs` (both dialogs and the
report), core `lcmd-core/src/fileops/split.rs` (part names, `.crc` format, part
discovery, the two jobs `SplitFile` and `JoinFiles`).

* Split: needs exactly one file under the cursor or marked (a toast otherwise).
  The dialog has the folder (an entry; the other panel's folder if it is writable,
  else this panel's), the part size (a drop-down of presets; "Custom size" shows
  a number and a unit KiB/MiB/GiB/KB/MB/GB), a note with the number of parts (it
  follows the typing) and
  "Create a checksum file". A folder that does not exist or too many parts
  (over 99,999) are refused inline. The parts are `name.ext.NNN`, the size file
  `name.ext.crc` (`filename=`, `size=`, `crc32=`, uppercase hex), the optional
  `name.ext.sha256` (the `sha256sum` format). An empty file gives one empty part.
  Parts, `.crc` and `.sha256` are checked for existing names before anything is
  written; a skipped or renamed part skips the whole split, a skipped `.crc` or
  `.sha256` only that file. Cancel or an error deletes the written parts.
* Combine: the parts are found among the panel's listed files by name, numbered
  consecutively from 001; a gap or a missing `.001` is a toast naming the missing
  parts. The `.crc` file is `name.ext.crc` (or Total Commander's `name.crc`).
  The dialog shows the parts and size, the target folder and the name (from the
  local `.crc` file, else the name without the number) and what the result is
  compared with. When the job has finished, a toast says "Joined … · verified
  (size, CRC-32, SHA-256)", or that nothing could be verified. On a mismatch an
  alert shows the differences with "Keep the file" (default) and "Delete the
  file" (destructive). A cancelled join removes the partial file.
* Both are refused with a toast naming the reason where the policy says so
  (no readable source; no writable folder in either panel).

GUI tests (ignored, X11 only; `LCMD_SHOT_DIR` saves screenshots):
`split_tests::split_dialog_writes_parts_crc_and_sha256_files`,
`split_tests::split_without_a_checksum_file_and_of_a_folder`,
`split_tests::combine_joins_the_parts_and_reports_the_verification`,
`split_tests::combine_reports_a_corrupted_part_and_offers_to_delete_the_result`,
`split_tests::combine_reports_a_missing_part_before_joining`,
`split_tests::combining_works_from_the_crc_file_and_menus_offer_the_commands`.

## Encode and decode

Commands `file.encode` (action `encode`, "Encode file…") and `file.decode`
(`decode`, "Decode file…"), category "File operations": Files menu, command
palette, configurable shortcuts (none by default). Code:
`lcmd-app/src/operations/coding_dialog.rs` (the encode dialog, starting both
jobs), core `lcmd-core/src/fileops/coding.rs` (names, options, the jobs
`EncodeFiles` and `DecodeFiles`), the formats in
`lcmd-formats/src/coding/` (Base64, UUE, XXE, yEnc, MIME, quoted-printable,
the line reader).

* Encode: works on the marked files or the file under the cursor (folders are
  left out; none left is a toast). The dialog (`encode-dialog`) has the folder
  (`encode-folder`; the other panel's folder if it is writable, else this
  panel's), the format (`encode-format`: Base64, UUE, XXE, yEnc, MIME),
  "Characters per line" (`encode-line-length`, 4–998; Base64, yEnc and MIME,
  MIME at most 76; UUE and XXE always have 61-character lines), "Break lines"
  (`encode-wrap`, Base64 only; off writes one line), "Split into parts"
  (`encode-split`) with an amount and a unit (lines, KiB, MiB), and a note
  (`encode-note`) naming what is written. The choices are remembered in
  `state.toml` (`[encode]`). Each file becomes `name.b64`, `name.uue`,
  `name.xxe` or `name.yenc`; MIME puts all files into one message,
  `name.eml` for one file, `attachments.eml` for several. Split output is
  `….001`, `….002`, … cut after whole lines (a line longer than a part is
  cut where the limit falls); yEnc parts are complete yEnc parts
  (`=ybegin part=`, `=ypart`, `=yend` with `pcrc32`), the size or the lines
  counting data of the file. Existing names go through the conflict
  dialog (a part cannot be renamed); a cancelled or failed encoding removes
  what it wrote.
* Decode: works on the marked files or the file under the cursor, read in
  name order as one input (so `a.b64.001`, `a.b64.002`, … are joined) into
  the other panel's folder (this panel's when the other cannot be written).
  The format is recognised from the first 64 KiB: a MIME message (header
  fields with `MIME-Version` or `Content-Type`), blocks with begin and end
  lines (`begin 644 name` … `end` for UUE and XXE, told apart by the
  alphabet; `begin-base64` … `====`; `=ybegin` … `=yend`, text around them
  ignored, several files in one input), else plain Base64 (one file named
  after the input without `.NNN` and `.b64`/`.txt`/…, or `name.decoded`).
  MIME: every part with a file name (`Content-Disposition` `filename`, else
  `Content-Type` `name`, RFC 2231 and RFC 2047 encoded) is written, base64,
  quoted-printable, 7bit, 8bit and binary; nested multiparts and attached
  messages are followed 16 levels deep. A name from a header must be a plain
  file name, checked like archive member names (no control characters, not
  absolute, no drive, no `..`, no folders; on Windows no device name such as
  `CON`); a refused name is a job error and that file is skipped, the others
  are written. Damage (characters outside the alphabet, a CRC-32 or size
  mismatch, a missing end line, a missing yEnc part) is a job error naming the
  file, whose data is kept. A line longer than 1 MiB ends the decoding with an
  error (unwrapped plain Base64 has no such limit). A cancelled decoding
  removes the file it was writing.

GUI tests (ignored, X11 only; `LCMD_SHOT_DIR` saves screenshots):
`coding_tests::encode_as_base64_in_three_parts_and_decode_them_in_the_other_panel`,
`coding_tests::decoding_a_message_writes_its_attachments`,
`coding_tests::encode_and_decode_need_files`.

## Find duplicates

Commands `file.find-duplicates` (action `find-duplicates`; Commands menu, command
palette, configurable shortcut, none by default) and
`mark.duplicates-but-first` / `mark.duplicates-but-newest` (Mark menu, context
menu of the rows, command palette). Code: core `lcmd-core/src/tools/duplicates.rs`
(walk, size groups, partial and full BLAKE3 hash, hard-link and link rules,
`FindDuplicates` job, `marks`, `sort_entries`), app
`lcmd-app/src/operations/duplicates.rs` (dialog, job, arrival of the result) and
`lcmd-app/src/tools/duplicates_view.rs` (result registry, chip, status note, view mode,
mark helpers).

* **Dialog** (`duplicates-dialog`): "Search in" (the marked items, else the
  folder; in a virtual listing the folder it stands for; there is no option for
  the other panel's folder), Compare by
  (same content / same name and size), Include empty files (off), Ignore files
  smaller than (KiB, 0), Include hidden files (the panel's show-hidden setting).
  The choices except hidden files are kept for the session. Enter starts.
* **Job:** `JobKind::Duplicates` in the queue with the usual progress window.
  Phase Listing is indeterminate ("Looking for files in …", files found);
  hashing is `Transferring` with files and bytes (totals grow when the full
  hashes are added after the partial ones). Cancel stops it; nothing is shown.
  Without duplicates a notice says so and the panel does not change.
* **Result:** a virtual folder `duplicates-<n>` (a `MemoryVfs` of the real files,
  like search results fed to a panel). Rows carry `duplicates.group` and
  `duplicates.path` extra properties; the Name column shows the full path
  (shortened at the start, tooltip with the whole path), the view mode gets a
  Group column after Name (`duplicates_view::results_mode`; not configurable),
  and every second group has the `duplicate-group-alt` class (Adwaita accent
  tint, light and dark). The listing keeps its group order whatever the sort
  (`store::sort_listing`, like the usage view). The chip "Duplicate files" is
  the search chip of the panel: click to search again, × to leave. Esc and
  "Leave results view" go back to the folder the search started from.
* **Operations:** view, open, copy, move, delete, packing and the context menu
  work on the rows as in search results; F8 offers the trash when the rows'
  file systems have one. After a job the result is checked again
  (`refresh_virtual_after_operation` calls `duplicates_view::refresh`), so
  removed files and the groups left with one file disappear.
* **Refresh:** the panel's refresh command (`refresh`, Ctrl+R) in a result, and
  the chip's refresh button (`search-chip-refresh`, only shown for duplicate
  results), call `duplicates_view::refresh`: core `duplicates::refresh` runs on a
  worker thread (`gio::spawn_blocking`) over the rows' groups (`groups_of`) with
  the criteria the search used, then the registered `MemoryVfs` is replaced and
  the panel reloaded. Files that are gone or no longer regular files leave; files
  whose size or modification time changed are hashed again (same name and size:
  compared by their new size, nothing read) and regrouped inside their old group,
  using one unchanged file as the reference; nothing else is read. Groups with
  fewer than two files disappear; an empty result stays open (Esc leaves).
* **Progress window:** the labels of the shared progress window
  (`Operations::show_progress`) are one ellipsized line of fixed width
  (48 characters, long paths are cut in the middle, the tooltip has the whole
  path), so its size does not change while a job runs (GUI test
  `the_progress_window_keeps_its_size_with_a_very_long_path`).
* **Mark helpers:** keep the first by path or the newest of each group and mark
  the rest (`Msg::SetMarks` replaces the marks); the policy layer
  (`policy_ui::decide`) makes them insensitive outside a result with the reason
  "Only available in the results of Find duplicates".
* **Last copies:** Delete (also to the trash without confirmation) that would
  take files of a group all of whose copies are marked asks once for the whole
  selection (`duplicates::fully_marked`): "Every copy is marked in {n} groups",
  with **Keep one of each** (default: unmarks the first by path of each such
  group and deletes nothing), **Delete all** and Cancel. When the files go to the trash, the
  question says so with their number, and **Delete all** moves them at once; before a permanent
  delete the usual confirmation follows. Copies a filter hides count as marked copies; the question says
  that they are not deleted.
* **Tests:** core unit tests in `lcmd-core/src/tools/duplicates/tests.rs`; GUI tests in
  `tools/tests/duplicates_tests.rs` (ignored; `tools/test-in-container.sh --ignored --filter
  duplicates`; `LCMD_SHOT_DIR` saves the screenshots `duplicates-dialog`,
  `duplicates-results` and their `-dark` variants).

## Disk usage (Alt+Shift+F7)

Command `file.disk-usage` (action `disk-usage`; Commands menu, command palette,
configurable shortcut). Code: `lcmd-app/src/tools/usage_view.rs` (dialog, scan, panel
behaviour), `panel/usage_bar.rs` (info bar), core in `lcmd-core/src/tools/disk_usage/`.

* **Dialog** (`adw::Dialog`, small): Folder (entry row with a Browse button;
  default: the folder under the cursor, else the active panel's folder, a usage
  panel's real folder), Show the biggest (5 to 500, default 20), List (Direct
  children / Biggest items at any level), Symbolic links (Do not follow /
  Follow), Mounted volumes (Stay on this file system / Skip mount points /
  Cross into other file systems), Size (File size, the default / Disk usage).
  Enter starts,
  Esc cancels. The choices (not the folder) are stored in `[disk_usage]`.
* **Scan:** `start_scan` on a worker thread; a 80 ms timer on the main loop
  delivers its events. The info bar of the tab that started it shows
  "Scanning <folder> - n items counted - size - current folder" and a Cancel
  button; Esc in the panel cancels as well. A cancelled scan leaves no trace.
  A finished scan opens the result in the active panel (a tab that is no longer
  active only gets a toast). If the cache covers the folder (same links and mount
  policy, the folder or a folder above it), the result opens at once.
* **Panel:** a `usage:` virtual location, so history, marks and the other
  commands work as in search results. The listing keeps its order (biggest
  first, Others last) whatever the tab's sort is. Brief and Thumbnails tabs
  switch to Full when a result opens in them (the list needs the Size column
  and the bars); other view modes and their definitions are untouched. The
  Name cell carries the share bar: CSS class `usage-bar-<percent>` on the cell,
  `linear-gradient` of `alpha(@accent_bg_color, 0.35)`, generated at start-up
  (Adwaita named colours, so light, dark and selection follow). In any-level
  mode the name is the path below the folder; every file and folder below
  the folder is a candidate (never the folder itself), so a folder and items
  inside it can both be listed. Bars and shares are then relative to the
  folder's total, not to the sum of the rows, which overlap. Others counts the
  items not listed; its size and files are those that no listed item contains
  (the folder's total minus the listed items that are not inside another listed
  item). Entering the Others row lists the next `view.top` items (ranks N+1 to
  2N, same order and mode) plus an Others row for what is left, and so on; the
  last page has none and the info line then reads "Items 4–6 of 7" (en dash).
  Shares and bars on every page are relative to the whole folder's total, so
  they stay comparable; Others' share is the rest. The page is part of the
  location: each `OTHERS_SEGMENT` after a folder is one page further, a folder
  opened from a page keeps it in its path, and Left or Backspace returns to
  that page with the cursor on the folder (from a page to the page before it,
  cursor on its Others row; from the first page to the folder's parent).
  Changing the count or the mode keeps the page number, clamped to the last
  page, as does a tree update that removes items. The path bar shows the real
  folder; the tab is titled "Usage: <folder>".
* **Info bar** (above the list; `usage-bar`, `usage-summary`, `usage-mode`,
  `usage-top`, `usage-measure`, `usage-rescan`, `usage-cancel`): folder, total
  and number of items (plus notes for an incomplete scan, unreadable folders
  and mount points not entered); the controls call `UsageCache::with_view`
  (no rescan, a history entry each, and the choice is saved in `[disk_usage]` so
  the dialog starts with it next time); the share bars fill the whole row (the
  `usage-bar-<n>` class sits on the row widget and is applied from an idle callback,
  GTK breaks the list when it is set while the cell is bound); Rescan scans again and returns to the same
  folder of the result.
* **Navigation:** Enter on a folder row opens `usage_location_of`; `..` and
  Backspace use `parent_usage_location` (the scanned root leads to the real
  parent folder, Back returns); in Full and Miller the Right arrow acts like Enter on a folder row and
  Left like Backspace (`panel/key_routing.rs` calls `usage_view::activate` /
  `go_parent`, which also puts the cursor on the row that leads back); Enter,
  Right and double click on the Others row open its next page (a location with
  one more `OTHERS_SEGMENT`); it is not a real file, so the context menu is not
  offered on it, it cannot be marked (`markable` in the reducer) and
  `operation_entries` skips it. Enter on a file opens it as usual. Leaving: see "Leaving results views".
* **Target equals source** (Ctrl+Shift+U) in a usage panel: the other panel shows
  the real folder of the item under the cursor (a file: its folder, cursor on
  the file; Others or no item: the folder of the view). Elsewhere it is unchanged.
* **Operations:** rows are the real entries, so copy, move, delete, rename,
  view and the clipboard act on the real files (the operation policy treats
  the panel like other virtual folders). After a job, items that no longer
  exist leave the cached tree (`apply_removed`), so totals and shares follow
  without a rescan, and the list is read again.
* **Leaving:** Esc, the command `panel.leave-results` and the close button
  (`usage-leave`, tooltip "Leave results view (Esc)") return to the real folder
  (`results_view::leave`); the Disk usage command inside a usage view does the
  same, so it toggles like Ctrl+B in the Branch view.
* **Tests:** `tools/tests/disk_usage_tests.rs` (ignored GUI tests:
  `tools/test-in-container.sh --ignored --filter disk_usage`); screenshots:
  `lcmd --screenshot FILE --scenario disk-usage --left DIR` (scenario
  `disk-usage-narrow`: an 820 px window; set
  `[disk_usage]` in `state.toml` and `[appearance]` in `settings.toml` of `--config-dir`).

### Leaving tools with Esc

Big tools (viewer, search, Preferences, multi-rename, synchronize folders)
open inside the main window (`window/inline_host.rs`) or, by the "Open in" settings,
in their own window or dialog. In both modes Esc leaves the tool (inline: back
to the panels with the focus restored; own window: the window closes), from
any focus position, unless an inner widget needs the key first:

* a non-empty search entry is cleared first (the second Esc leaves; in
  Preferences this also holds in the dialog, where the entry consumes Esc and
  therefore closes the dialog itself when it is empty);
* an open popover, drop-down or combo list closes first;
* a shortcut-capture or inline-editing row cancels its edit first;
* a running search is stopped first; a confirmation dialog ("Save changes?")
  handles its own Esc.

`window/tests/inline_tools_tests.rs` checks this for every tool in both modes. Keys of the
tests that target a separate tool window need `LCMD_KEYS_TITLE_PREFIX` (the
headless X server has no window manager).

### Leaving results views

Panels that list the output of a feature instead of a real folder (disk usage
views, search results fed to a panel, duplicate results, the Branch view) share one way out: the
command "Leave results view" (`panel.leave-results`, command palette, default
shortcut Esc; `lcmd-app/src/panel/results_view.rs`) navigates to the real folder the
view was opened from (usage: the folder the view shows; search: the folder
before feeding; branch: its folder) as a normal navigation, so Back returns to
the view. The usage info line has a close button and the search chip its "x"
(both "Leave results view (Esc)"); the Branch view has no header, it also
toggles with Ctrl+B. Esc keeps its other meanings first, in this order: dialogs,
inline tool pages, viewer, terminal, command line, path entry and inline name
editors consume it (the shortcut only fires while the focus is in the panel
list or nowhere in particular, such as right after a progress window closed, not in a popover or text field); the quick filter is closed (its
controller); a running disk usage scan of the tab is cancelled; only then the
results view is left. In a normal folder Esc does nothing new.

The rule for every in-panel result view (usage, search results, duplicates,
Branch view; any new one must be added to `results_view::origin`): the same
Esc, the same command, the same chip or header close button, and the same
priority list as above. A feature that opens a result view focuses the panel's
list when its job or dialog ends, so Esc works at once.

The path bar of such a panel shows a readable title instead of the internal
`virtual://…` or `trash:///` text (`lcmd-app/src/window/location_title.rs`, also the
tab title, except in the trash): "Search results: <pattern> in <folder>", "Duplicate files",
"Branch view: <folder>", and for the trash "Trash" or "Trash › <item> ›
<folder>" (the disk usage view keeps showing the real folder). The title is
ordinary entry text: Ctrl+L or a click selects all of it, so typing replaces it
with a real path that Enter opens; pressing Enter on the unchanged title does
nothing but return focus to the panel, and Esc restores the title.

## Slow reads and folders that disappear

**Loading page** (page `loading` of `content_stack`, `loading_page` in
`ui/panel.blp`): after 300 ms without any row, in every kind of folder, a title,
the folder's name (and server), a spinner and Cancel (it takes the focus when
the list had it). Rows that have arrived, also those of a cached listing, are
shown and usable instead. Escape in the panel cancels any running read, with the
page or without it (command `nav.cancel-loading`, "Cancel loading", no key of
its own); otherwise Escape keeps its other meanings. Cancelling
(`Msg::CancelLoad`) goes back to what the tab showed before, with its history,
marks and cursor, without reading it again; late results of the cancelled read
are ignored. Where there was nothing before, the error page says "Reading was
cancelled".

**Stalled reads** (`lcmd_core::stall`, local and remote folders only; archives
and virtual listings take as long as their work does). After 10 s without
progress the page says "Still waiting for <host>…" (the status line does when
rows are shown). After 60 s, a read that shows nothing is given up: the error
page with the reason and Retry. Rows on show are never replaced by it. The
built-in SFTP and FTP clients, cloud storage and plugins have time limits of
their own, so lcmd adds none. While a dialog is open (a password, a host key, a
certificate) the time does not count.

**A shown folder that disappears** (deleted, renamed away; noticed by the
watcher, a refresh or after an operation): the tab goes to the nearest folder
above it that exists, the cursor where the folder was, with the notice "The
folder “x” no longer exists" (`Msg::FolderVanished` → `FolderGone`). It looks
again after half a second first: a folder made again at once is read anew and
kept. A server that does not answer, or a permission error, keeps the error
page; so does a folder typed or opened that was not there, and a locked tab. A
background tab moves when it is shown. An archive that is gone leads to the
folder that held it. A drive that is removed is handled as described under
"Places" (lcmd moves off it with a notice naming the drive). New folder (F7)
never makes the shown folder or a parent of it again. On a server that does not
answer, its progress window appears after a second and says after five more
"Still waiting for <host>…", as a transfer does; Cancel ends it.

Renaming the folder, or one above it, counts too, whether lcmd or another
program did it. The folder's watcher does not report all of these: on Linux each
folder above is also watched for being moved (`window/ancestor_watch.rs`), on
Windows the parent is watched for the folder's name. A network mount that is
polled has no watch above it.

Tests: `tools/test-in-container.sh --ignored --filter slow_gone`
(`window/tests/slow_gone_tests.rs`).

**Saved folders that are gone at start** (`window/saved_folders.rs`,
`lcmd_core::model::saved_folder`): a restored tab whose local folder is gone,
or whose archive file is, shows the nearest folder above that exists (the gone
folder is not kept in its history), and one notice covers all of them ("The
folder “x” no longer exists", "3 folders no longer exist"). Each place is looked
at on its own thread. A tab keeps its location, with the error page as before,
when the folder may only be out of reach: a network place; a path under
`/media`, `/run/media`, `/mnt` or `/Volumes` with nothing mounted on the way to
it; a mount point of `/etc/fstab` or an automount that is not mounted; a GVfs
share that is not mounted; a permission or I/O error; on Windows a missing
drive or share. A locked tab keeps its folder too. Tests: `--filter
saved_folder`.

## Pages instead of the list (errors, diagnosis, loading)

When a folder cannot be shown, the panel replaces its list with a page: the
error page ("Permission denied", "Unable to open folder", with Retry), the
diagnosis page of a partition that cannot be browsed (Copy details, Retry) or
the loading page. The focus stays in that panel (it moves to the page's
button when the list had it), so the panel's keys keep working:

* Left and Backspace go back to the **parent** of the failed location, with the
  cursor on the entry that failed (the same as in a list). This also holds
  when the location was reached by the path bar or history; Alt+Left and
  Alt+Right still walk the history. Right does nothing on such a page.
* Enter, keypad Enter and Space press the focused button of the page ("Open
  as administrator", Retry, Copy details), like any button; Up and Down move
  between the buttons of the error page.
* Tab switches panels as usual; Tab and Shift+Tab inside the page reach its
  buttons; Left and Right never move the focus to the other panel.
* An editable or an open popover inside the page keeps its own arrow keys.
* Same in every view mode and in both panels. Tests:
  `tools/test-in-container.sh --ignored --filter error_keys`
  (`panel/tests/error_page_keys_tests.rs`) and `--filter panel_keys_enter`
  (`panel/tests/panel_keys_tests.rs`).

While the page area of a panel is lower than 400 px (stacked panels of a small
window), the error and diagnosis pages have no icon and small margins (class
`panel-low`), so the reason and, on the error page, Retry are in view; the
error page is also compact below 360 px of width (`PanelView::follow_page_room`,
test `--filter low_page`).

The title of the error page is "Permission denied" when the listing failed for
lack of permission (`LoadState::Failed::denied`, from
`VfsError::is_permission_denied`, not from the translated message), else
"Unable to open folder". Enter, Right and Ctrl+Page Down on a disk image or
archive whose file cannot be read open it like a readable one, so this page
says why (content detection used to fail silently and treat the image as a
plain file: nothing happened). Enter on an unreadable plain local file shows
the notice "Cannot open “name”: permission denied" instead of launching an
application.

### Open as administrator

`elevate/mod.rs`; core `lcmd_core::elevate`, URIs in `lcmd_gio::admin`. Two
backends, chosen once (`elevate::backend`): the **helper** (an app-wide
administrator mode, the normal one on Linux) and, where the helper cannot run
(Flatpak, the AppImage, no `pkexec` or no helper program), the per-location
**GVfs admin backend** described after it.

* Keyboard: the page has two buttons below each other, "Open as
  administrator" (when offered) and "Retry". The administrator button has the
  focus when the page opens, else Retry. Up and Down move between the buttons;
  A and R (also Alt+A and Alt+R, the underlined mnemonics) press them;
  Left (parent) and Tab (other panel) keep their panel meaning. Other letters
  do nothing there (no type-to-search without a list). GUI test
  `elevate_page_keys`.
* Offered (button `elevate_button` above Retry, sentence "Open as
  administrator") when the failure is a permission error, the location is
  local (a folder, or an archive or disk image that is a local file, also
  nested members), a backend is available and, with the helper, the window is
  not in administrator mode yet. On Windows the page's description ends with
  "To open it, run lcmd as administrator." instead.
* The command `nav.open-as-administrator` (`win.open-as-administrator`,
  Navigation, no default key; Commands menu, palette, keyboard editor) acts on
  the active panel: the location of its "Permission denied" page; else the
  folder, archive or disk image under the cursor; else the panel's folder with
  the cursor on the same entry. The context menu of local folders, archives and
  disk images has it, and so has the notice about an unreadable file (its
  folder, cursor on the file).
* **Administrator mode (helper).** The command starts `lcmd-helper` with
  `pkexec` (polkit's own dialog asks for the password; lcmd never handles one),
  and when it answers, both panels (all tabs) reload through it; if the
  command's target is not what a panel shows, that panel navigates there, with
  the cursor on the entry. From the error page the failed location is simply
  listed again. A banner (`AdwBanner` `elevation_banner`, below the header bar)
  says "This window works with administrator rights" and has the button "Leave
  administrator mode"; Tab reaches the button and Enter or Space press it. The
  command `nav.leave-administrator` (`win.leave-administrator`, "Open without
  administrator rights", Navigation, no default key; Commands menu, palette,
  keyboard editor; offered only in the mode) does the same, from the keyboard;
  panels reload when the mode ends and the helper process ends.
  Cancelled or failed authentication ("Authentication was cancelled", "You are
  not authorized to act as administrator") and a helper that cannot start give
  a toast "Could not switch to administrator mode: …" and change nothing. A
  helper that dies ends the mode with a toast and a
  reload. When lcmd itself runs as root the banner is permanent, without the
  button, and nothing is offered.
* In the mode: commands refused by `DenialCode::Elevated` (trash, Edit,
  Test/Update archive, writes into archives) are insensitive with the reason as
  tooltip and toast, as in `operations/policy_ui.rs`; there is no folder watcher, so
  panels reload after jobs and with Ctrl+R; copies and moves between panels run
  in the helper (the job's progress follows its byte count). Opening files with
  applications, the terminal, the external editor of other tools and shell
  commands run as the user.
* **Owner of the copies** (`file_ops.admin_copy_owner`: `ask`, `target_folder`,
  `original`; Preferences > File operations, hidden without Unix permissions).
  With `ask` a copy, unpack or synchronization that the helper writes asks once,
  before its first write, "Who should own the copies?"
  (`JobQuestion::CopyOwner`): Cancel (default, Escape), "Folder's owner",
  "Original owner". The check "Always use this answer and don't ask again"
  (unticked; not counted with Cancel) puts the answer into the setting, which
  "Ask" in Preferences takes back. Not asked when the owners are the same user, for a move, for
  Pack or outside the mode; archives unpacked together share the answer. A
  change of the setting reaches the running helper at once. GUI tests:
  `--filter copy_owner_tests`; jobs: `helper/owner_tests.rs`.
* In the mode the path bar asks the helper, off the main thread, whether a typed
  path is a folder or a file, and lists its completions through it
  (`places/navigation/`). In a normal window a path the user may not read stays
  refused, and typing one never asks for a password.
* The mode is never saved: a session holds plain local locations, and a new
  window or a restart starts with normal rights.
* **GVfs fallback.** The command mounts `admin:///` with a `GtkMountOperation`
  (polkit asks; lcmd never handles a password, never spawns `sudo` or
  `pkexec`) and then navigates to the location with the outermost local path
  replaced by `admin:///<escaped path>` (`gio::File::for_path(p).uri()` with
  the scheme swapped, so spaces, `#`, `%`, newlines and non-UTF-8 bytes stay one
  path). A cancelled or failed mount still navigates there and shows the GVfs
  message on the error page (title "Unable to open folder"); Left goes to
  the parent like on every error page, Retry mounts again (it asks again).
  Locations under `admin:` show a badge before the path entry: a flat button
  (`dialog-password-symbolic`, `warning` and `elevated-badge` style classes,
  tooltip "Opened as administrator. Click to return to normal rights").
  Clicking it, or the command `nav.leave-administrator`, navigates that panel
  to the same path with normal rights (`lcmd_core::elevate::unelevated`: the
  outermost container of an archive or disk image is mapped, the member path
  stays; the cursor goes on the same entry). File operations there go through
  `GioVfs` (kind `gvfs/admin`, "Local file system (as administrator)", POSIX
  traits) and the operation policy as usual. Archives and disk images inside
  are read-only. Typing `admin:///…` in the path bar opens that path the same
  way (with the helper it enters the mode and shows the local path). The
  session saves such locations in their unelevated form (`SessionFilter` with
  `with_unelevate`), so a restart asks for nothing.
* Tests: `tools/test-in-container.sh --ignored --filter elevation_`
  (`elevate/tests/elevation_mode_tests.rs`: a test hook starts the `lcmd-helper` binary with
  the user's own rights instead of `pkexec`, a stand-in that exits like
  `pkexec` after a cancelled authentication, a helper that is killed;
  `a11y_audit_administrator_mode_banner`) and `--filter elevate_`
  (`elevate/tests/elevate_tests.rs`, the GVfs fallback; the scheme list and the mount are
  faked). Real polkit dialogs need a desktop session.

## Search (Alt+F7)

Search also answers to Ctrl+Shift+F, Pack (Alt+F5) to Alt+Shift+F5, Unpack (Alt+F9) to Ctrl+Shift+F9, and Places (Alt+F1, Alt+F2) to Ctrl+[ and Ctrl+]:
the Alt+F keys are grabbed by GNOME and KDE (application menu, run dialog,
move/minimize/restore window), so a second default that both desktops leave
free is always bound. The first key is shown in menus and on the button bar;
a customised keymap replaces both.

Preferences > Windows > Tool windows > "Open the search (Alt+F7)" (`search.open_in`) chooses where the
search opens; it applies the next time it opens.

- `window_overlay` (default): the search fills the content area of the main window
  as the `search` page of `content_stack` (next to `panels` and `viewer`), like the
  inline viewer. The header bar keeps the window controls, shows "Search — <folder>"
  (also the window title) and the labelled back button; the toolbar is hidden and the main menu
  disabled. Panel shortcuts and type-to-search are inert, and so is the command
  palette (Ctrl+Shift+P); only Alt+F7 does something: it focuses the open search.
  Esc stops a running search, then closes the page and returns the focus to the
  panel row it came from. Go to file, Show in panel and clicking the "Search
  results" chip (re-opens the search inline with the same options) act on the panel
  and close the page. View (F3) opens the viewer (placement per `viewer.open_in`);
  inline it covers the search page and Esc returns to the search with its results.
- `separate_window`: a separate transient window, as before.

Both placements have the same widgets (`search/search_window.rs`, `ui/search.blp`).

**Two parts in one window.** A compact *search bar* on top and the results taking
the rest of the window (a list that is never shorter than 160 px).

- *Row 1*: *File name* (a `GtkEntry` with a Glob / Regular expression drop-down and
  the recent-patterns button) and *Containing text* (Text / Regular expression /
  Hex bytes). *Row 2*: the folder (an entry with a folder picker), the **Filters**
  button and *Search*, which turns into *Stop* while a search runs. Tab walks them in
  this order and every focused control shows a focus ring (the window is created with
  keyboard focus visible). In a narrow window (600 px or less) each entry and its
  buttons take a line of their own, and Filters and Search move to the right below them.
- **Filters** opens a popover (a scrolled list of the former rows, in groups): Match
  (Find, Match case, Whole words, Text encoding, Exclude names, Comment contains),
  Size and date, Attributes (Hidden, Read-only) and More places and options
  (additional folders, maximum depth, Follow symbolic links, Stay on this file
  system, Search inside archives). Enter in one of its fields starts the search and
  closes it; Esc closes it and returns the focus to the button.
- Every filter that differs from its default shows as a **chip** under the search bar
  ("Files only", "Size at least 2.00 KiB", ...); its x button puts that filter back
  to the default (`Form::chips`, `Form::clear_filter`).
- A glob takes `*`, `?`, `[abc]`, several masks separated by `;` and `|mask`
  exclusions. A regular expression matches anywhere in the name. Without Match case
  both are case-insensitive. Symbolic links count as files, unless Follow symbolic
  links is on. The start folder itself is a candidate like any other entry.
- Invalid input is never ignored: a bad regular expression (name or text), hex
  pattern, number or date gets an inline error under the bar (the field turns red)
  and Search stays disabled until it is fixed.

**Results** are a `GtkColumnView` of *Name* (with the file icon), *Folder* (relative to
the folder searched, with the full path as a tooltip; the full path when several
folders are searched), *Size*, *Modified* and, for a text search, *Match*: the first
matching line with the match in bold (`SearchHit::snippet`, found by the search
thread while it reads the file; a hex search shows the offset). Clicking a header
sorts (a sort that is on while results arrive keeps the list sorted); the list is a
`gio::ListStore` of row objects behind a type-ahead filter, the sorter and a
`GtkMultiSelection`. Rows are built on the search thread, taken from the queue in
batches (at most 8 ms of the main loop per turn) and added with one model change.
Before the first result and when nothing is found the area shows an empty state
(`AdwStatusPage`): "Search for files", "Searching...", "No results" (with the number
of issues and the last one, if any), "Search stopped" or "The search failed". While
a search runs a line above the results shows a spinner and the folder being
searched (`SearchEvent::Progress`, at most ten times a second).

**Keys.** Focus starts in the file name. Enter in any search field (re)starts the
search, also while one runs. Esc stops a running search; then clears the result
filter; then closes the window or page. Down in the name, text or folder field moves
into the results (the first result is selected). In the results: Enter (or a double
click) goes to the file, F3 views it, F4 edits it (the keys of the Open, view and edit
commands), Shift+F10 or the Menu key opens the context menu (also the right mouse
button), and typing filters the list by name and folder (Esc clears it). The
commands "Go to the file name in search" (Alt+N), "Go to the text in search" (Alt+T),
"Go to the folder in search" (Alt+D), "Show the search filters" (Alt+F) and "Filter
the search results" (Alt+R) are shortcut-only commands (`search.focus-name`,
`search.focus-text`, `search.focus-folder`, `search.filters`, `search.filter-results`),
rebindable like all shortcuts and listed in the shortcuts dialog. The buttons carry
mnemonics (Alt+S Search, Alt+G Go to file, Alt+P Show in panel, Alt+F Filters).

**Context menu** (`results.*` actions on the list): Go to file, View, Edit, Copy path
(every selected result, one per line), Show selected in panel and Show all in panel.
*Show in panel* (the button, and the two menu items) lists results in the active
panel as a virtual folder; copy, move and delete of results go through the normal
jobs there. The panel's cursor is on the result that was selected in the search.
The Name column says where each item is (`lcmd_core::result_path`): the path below
the searched folder, or, with several folders or outside it, the whole address
(shortened at the start, the whole of it in the tooltip). Type-ahead, the quick
filter and F2 work on the file name, sorting by name too.

A move by drag and drop or cut and paste out of a results list drops the rows
of what has gone, in every window that shows such a list, as Move (F6) does.

**Rows that are gone** (search results, duplicates, disk usage;
`panel/results_check.rs`, `lcmd_core::results_check`). Nothing watches the files
of a list. After an operation of lcmd every tab that shows a list, hidden ones
too, drops the rows of what has gone; a list that comes on show, or whose window
becomes active, is looked at for files another program removed. This is done in
the background. In duplicates a file left without a twin goes too. A server or
network mount is not asked when the window becomes active, when a list is shown
only for up to 100 rows, after an operation only for what it touched; a row in
an archive stands as long as the archive is there, unless an operation touched
it. A branch view is read again with Refresh instead. GUI tests:
`panel/tests/results_check_tests.rs`.

**Undo in results lists** (search results, duplicates, branch view, disk usage).
A list keeps the rows it dropped (`lcmd_core::DroppedRows`; disk usage keeps
the removed nodes of its tree). After an undo that brought items back they are
listed again, a duplicate with the other rows of its group, and in the results
panel the cursor goes to the first returned item; after an undone rename it
follows the item. A row is only brought back for an item that is there and has
the same kind and size. A disk usage folder scanned again since the delete does
not have it any more. GUI tests: `panel/tests/results_rows_tests.rs`.

The last used options and the 12 most recent name patterns (the same pattern kind as
the pattern dialog) are kept in the session; the clock button next to the name lists
them.

**Results in a panel.** A panel that lists search results shows the filter chip
look with a "Search results: *.rs" chip (a regular expression is shown as
`/^a/`; "· contains text" is added for a text search; the tooltip names the folder).
A filter on top of the results gives a second chip, "Filter: ...", next to it. The
chip belongs to the tab, like the filter chip. Clicking it re-opens the search with
the same options; the x button (or navigating away with the history/parent
commands) leaves the results and returns to the folder the panel showed before.

GUI tests (ignored, own process, X11), each in an `inline_` and a `separate_` variant:
`search_tests::{inline,separate}_search_keyboard_regex_default_button_and_type_filter`,
`..._search_keys_move_between_bar_and_results` (Enter, Down, Alt+N/T/D, type-ahead
filter, Esc order, Enter on a result), `..._search_sorting_menu_and_copy` (sorting,
Shift+F10, Copy path, Show selected in panel), `..._search_empty_states`,
`..._search_stays_responsive_while_results_stream` (30,000 results: no main-loop
stall; Esc stops a big search), `..._search_remembers_options_and_recent_patterns`,
`..._search_results_chip_feed_leave_and_reopen`,
`search_window::tests::{search,separate_search}_go_feed_copy_delete_and_stop`,
`search_layout_tests::{inline,separate}_{default_size,small_window}` (compact bar, room
for the results, the Filters popover by key, chips) and
`search_tests::inline_search_owns_keys_title_viewer_return_and_go_to_file`;
`LCMD_SHOT_DIR` collects screenshots.

## Showing one panel

Show > "Show only left" and "Show only right" (labelled "top" / "bottom" while
the panels are stacked, like the Left and Right menus) are two check items. At
most one is checked; activating the checked one returns to both panels, so there
is no separate "both" item. Shortcuts: Alt+Shift+F1 and Alt+Shift+F2
(`show.only-left`, `show.only-right`, rebindable). Hiding a panel hides it
completely and moves the focus and the active state to the visible one. The
hidden panel keeps its tabs and location, and F5/F6 still use its location as
the target (the dialog shows it). Tab only refocuses the visible panel. Quick
View (Ctrl+Q) shows both panels while it is open; when it closes the
one-panel state returns and the visible panel becomes active. Orientation
changes and the terminal split do not change the choice. The state is saved as
`layout.visible_panels` (`both`, `left`, `right`). A legacy
`layout.single_panel = true` is converted by the active panel on load, and the
old `show.single-panel` command id remains as a shortcut-only command that shows
only the active panel.

Automatic single-panel mode (`layout.auto_single_panel`, off by default;
`layout.auto_single_panel_width`, default 1000, 400 to 4000 logical pixels,
Preferences > Panels): when the window width falls below the limit, only the
active panel stays. The width is the window's, not the panels'. It is
evaluated at startup (once the window has a size), when the allocated width
changes (`LcmdWindow`'s `size_allocate`: resize, maximize, tiling; it excludes
the client-side shadow and resize border, so it is the visible width) and when
either setting changes. It acts only when the width crosses the limit
(`lcmd_core::auto_panels::AutoPanels`): a manual show or hide wins until the
next crossing, and growing past the limit shows both panels again only if the
automatic hide is still in effect. The automatic state lives in the window and
is never written to `layout.visible_panels`, so a narrow start does not make
the next wide start single-panel. Turning the mode off restores both panels if
it had hidden one.

## Commands the file system does not allow

Commands that depend on the file system (copy, move, rename, delete, new
folder, pack, unpack, test, view, edit, clipboard, search, synchronize, folder
sizes, branch view) follow the operation policy
(`lcmd-core/src/fileops/policy.rs`) with the file-system info of the active panel and,
for copy, move and synchronize, of the other panel. A denied command:

* is insensitive in the menus (main, panel and context), the toolbar, the
  function-key bar and the command palette (greyed, with the reason as the row
  tooltip); buttons carry the reason as tooltip ("Delete: ZIP archives are
  read-only"). Implementation: `operations/policy_ui.rs` disables the `win.<action>`;
* shows a toast with the reason when invoked by its shortcut, e.g. F7 inside a
  ZIP: "Folders cannot be created inside archives". The shortcut controller asks the policy
  before activating the (disabled) action, so the key never fails silently and
  no job starts.

While a panel's listing is still loading its info is unknown and the commands
stay enabled (the jobs check again). Availability is re-evaluated after every
state change: navigation, tab and panel switch, refresh. Copying out of an
archive, mount or share that is read-only stays enabled.

Archive panels keep what worked before: F8 and Shift+Delete delete members of
a ZIP or TAR (not of 7z or RAR), F5 into a ZIP or TAR archive from a local panel
adds the files, and so do paste and drag and drop (the same job and checks); F5
out, unpack, test and view work for every format. In an archive of a plugin F5 into it, paste, F7,
new file, F2 and F8 work as far as the plugin's manifest allows, else with the reason ("… do not
support deleting"); moving into it and out of it is refused as for ZIP. In all others new
folder, rename, move, cut, pack and the external editor are refused,
and so is everything that would modify a RAR, or an archive on a read-only
mount (the mount's reason is shown).

GUI tests: `tools/test-in-container.sh --ignored --filter policy_ui` (ZIP
panel: F7/F6 insensitive with the toast and no job, F8 still deletes a member,
copy out stays enabled, sensitivity returns after leaving the archive, tooltips on the function-key
buttons, a fake read-only mount shows "This folder is on a read-only mount
(ext4)"). Screenshots of the toast and the open Files menu in both colour
schemes: `LCMD_SHOT_DIR=/some/dir tools/test-in-container.sh --ignored --filter
policy_screenshots` (writes `policy-toast-*.png` and `policy-menu-*.png`).

## Trash

The trash is the location `trash:///`, served by `TrashVfs` in `lcmd-core`
(backends: the `trash` crate, or GVfs through `lcmd-gio`; see the [guide](guide/files.md#trash)).
Command "Show trash" (`nav.trash`) and the Places entry open it in the active
panel. Whatever view mode the tab has, the panel shows Name, Size, Original
location and Deleted (header click on Deleted sorts by deletion time); the tab's
own mode returns when the panel leaves the trash. The Original location column
shortens long paths in the middle (both the drive or home folder and the folder
name stay visible) with the full path as tooltip. Restore (`file.restore`) and
Empty trash (`file.empty-trash`) are insensitive elsewhere with the toast "This
works only in the trash"; copy or move into the trash, Rename and New folder
are refused with the reason. Enter on a symbolic link of the trash (it is not
followed there) says in a toast to restore it or copy it out. F5 and F6 out of the trash use the item's own
permissions and time (`TrashVfs::stat`), also for "if newer" and in the conflict
question; only the listing (`read_dir`) dates an item by its deletion. Restore
asks the conflict question when the original name is taken. Where nothing can be
replaced or merged (a folder and a file; in the Recycle Bin, whose folders cannot
be read, also two folders) it asks "Name already taken" (`JobQuestion::NameTaken`)
with Abort, Skip and the two renames only (in the drop-down "Action"). An "Overwrite" given for all does not
fit there: this question then comes once more, and its "Apply to all" holds for
all such items. An original path that is not absolute or has `..` is
refused for that item.

GUI test (own process, isolated `XDG_DATA_HOME`):

```sh
tools/test-in-container.sh --ignored --filter trash_shows_original_locations
tools/test-in-container.sh --ignored --filter trash_path_bar
tools/test-in-container.sh --minimum --ignored --filter trash_shows_original_locations
```

Screenshots: `--scenario trash` and `--scenario empty-trash`, light and dark
(config `appearance.theme`), with `XDG_DATA_HOME` inside a scratch folder.

## Undo

`edit.undo` (action `undo`, Ctrl+Z, File operations; Files menu, palette) reverses
the newest entry of the window's journal (`lcmd_core::undo`, last 20 operations,
memory only). Jobs record what they really did through an `UndoRecorder` set with
`Operation::set_undo` in `Operations::submit_with`; the entries are filed when the
job ends. New files made by the dialogs (Shift+F4, paste as file) file their
entry directly. The undo itself is the `Undo` operation (a job of kind `Undo`,
background, with the usual conflict questions): moves go back through `Move`,
trash entries through `Restore` by the trash item locations found by comparing
the trash before and after the delete, created items go to the trash after their
tree (size and modification time of files, names below folders) is checked, up
to 100 in one call of the trash (`ops::TRASH_AT_ONCE`, as Delete); when a call
fails, what is left of its part goes one by one, so each item has its own result.
Steps that no longer apply are dropped with a reason; steps skipped at a
question or not reached after Cancel stay in the journal.

What the user skipped does not make a copy, move or delete incomplete: the
message says what was done and how many items were skipped ("Copied items ·
1 skipped (a)"). When every item the job was given was skipped, it says that
nothing was done instead: "Nothing copied", "Nothing moved", "Nothing moved to
the trash" or "Nothing deleted".

The message of a finished job that filed a move, rename or move to the trash has
an Undo button (`Operations::undo_entry`), unless it has Details. It reverses
that entry only: with newer entries, or once it is undone, it says so and does
nothing. A toast has one button, so a move's message has no Show.

The job starts in the background. When it still runs after a second (and no
other progress window or question of its own is shown), its progress window
comes up, with the count of steps, Pause and Cancel. A cancelled undo or
Restore ends with "Undo cancelled · 3 of 10 items done"; the finished ones stay
as they are.

The main menu item is relabelled by `Operations::journal_changed`
("Undo move of 3 items", "Undo moving 1 item to the trash", ...); `undo` is a
policy action, so with an empty journal it is insensitive, its toolbar tooltip
says "Nothing to undo. Only moves, renames, ..." and the shortcut shows that as
a toast. The shortcut controller does not fire in text fields and the terminal.
A multi-rename batch is an entry of its own whose undo is the multi-rename log's,
as a job as well; cancelled, the entry keeps what is still renamed.

A restore, or a move that took something out of the trash, records no step but
is filed as `Action::TrashExit` (one for several in a row; the menu item says
"Undo"). Undo on it removes it and toasts "Restoring or moving out of the trash
cannot be undone. Undo again for “…”." with the menu text of the entry below;
nothing is reversed. The steps that moved those items to the trash leave the
journal without a word (`Journal::forget_trashed`), and so does an entry that has
no other steps: Undo never offers to restore what is not in the trash any more. A
folder restored in part is still there and keeps its step.

GUI tests (own process, isolated `XDG_DATA_HOME`):

```sh
tools/test-in-container.sh --ignored --filter undo_tests
tools/test-in-container.sh --minimum --ignored --filter undo_tests
```

## Network locations

**SSH key passphrases.** The "Key passphrase" box has, only while an SSH agent answers,
"Add the key to the SSH agent" with "Keep the key" and "Confirm each use of the key"
below it (insensitive until ticked; on Windows the check alone; "Confirm each use" is
left out, and in Preferences too, when the agent's socket is GNOME's, `gcr/ssh` or
`keyring/ssh` under the runtime folder, as that agent cannot ask). A key that the agent
holds although a passphrase is asked for, or the location's key file that it holds when a
password is asked for or the login is refused, is said in the box. It is filled from
`network.add_key_to_agent`, `network.agent_key_lifetime` and
`network.agent_key_confirm`, which an "Unlock" writes back, so a box that asks again or
for another key shows the choice as it was set. The key is added after the login worked
and a toast says so, or why not; there is no question after connecting. Preferences >
Network lists the three settings while an agent answers when Preferences opens. Without
an agent the box offers "Remember passphrase" (keyring) instead. The form of a saved SFTP
location has a row "Remembered key passphrase" (the key file as subtitle, a button that
forgets it) for each of its key files the keyring holds one for, found without reading
it; the form of a plugin's place has "Remembered answers" with a button that forgets
them. GUI tests: `--filter sftp_auth`, `--filter sftp_builtin`, `--filter places_tests`
and `--filter plugins_tests`.

**The `Include` line.** With `GVfs` serving SFTP, a key file in the form makes lcmd find
out once per form, off the main thread, whether `ssh` reads `~/.ssh/config.d/lcmd`: it
writes that file (its own) with a block for a probe host, asks `ssh -G`, and puts the
file back. While it does not, the form shows below the key file the switch "Add a line to
~/.ssh/config when saving" (off) with the reason, and the line. Saving with it on adds the
line, keeping `config.lcmd-backup`; a failure is a toast and the location stays saved.
Nothing else writes `~/.ssh/config`: with the switch off the login asks "Let SSH read
lcmd's settings?" (Cancel by default). Nothing is offered with the built-in client,
without a key file, or when the check cannot run. GUI tests:
`--filter sftp_auth_key_file`.

FTP and FTPS through the built-in client (always where GVfs does not serve the
scheme, as on Windows, else `network.ftp_builtin`): the form offers FTP, "FTPS" and "FTPS, implicit TLS",
with "User name (empty: anonymous)"; FTP shows a note that nothing is
encrypted; "Advanced" holds "Encoding of file names"; a stored certificate is a
row "Trusted certificate" with a button that forgets it. An untrusted
certificate opens a question with the problems, holder, issuer, names, validity
and SHA-256 fingerprint as selectable plain text; Cancel is the default and the
close response, "Trust once" and "Always trust" are not suggested. "Always trust"
is offered for a saved location (stored at once) and, in Connect to server, when
"Save as network location" is checked: then it is stored only with the location
that is saved after the connection worked, for the host and port it was chosen
for. A later attempt in the same open dialog does not ask again and keeps the
choice; closing the dialog drops it. A saved password over plain FTP is announced once per server before
it is sent ("Send the password to ... unencrypted?", Cancel the default). GUI
tests: `tools/test-in-container.sh --ignored --filter ftp_builtin`.

Network > "Manage network locations…" (command `network.locations`, no default
shortcut; palette and menu) opens a dialog with the saved locations as a boxed
list: title = name, subtitle = "URI · credential state" (Password in keyring,
Password stored encrypted in settings, Asks for password, Asks for password
(none saved yet), Anonymous); a key icon marks a saved password. The header has
Add (+); the bottom bar has Edit (F2), Duplicate and Delete (Delete key; asks
"Delete “name”?") on the left, Test connection and Connect (suggested; Enter or
a double click on a row) on the right. Test connection mounts the location with
its saved login and the connection timeout and reports the result under the
list. For cloud storage a failure also shows a collapsed "Details" section
(HTTP status, the service's error code and message, the connection problem) as
selectable text; the same section appears under "Connection failed" in the
Connect to server dialog. Secrets and signatures are never part of it. Without
locations an empty page offers "Add location". Escape closes.

The Add/Edit form (Cancel and Save in the header, Enter in a field saves)
groups Server (Name, Protocol drop-down of the installed GVfs backends, Host,
Port (optional), Folder (optional)) and Login (User name; Password: Ask every
time, Remember password, Anonymous; a password field for Remember password,
titled "New password (empty keeps the saved one)" when one is saved; a "Saved
password — ••••• saved" row with "Remove saved password"). When Preferences >
Network > "Save passwords of network locations" is "Never store", Remember
password shows a note instead of the password field. Problems appear under the
form in sentence case and mark the field ("Enter a host name.", "The port must
be a number from 1 to 65535."). Switching a location away from Remember
password forgets its saved password.

"Connect to server…" (command `network.connect`) lists the saved locations
("Saved locations"; activating one connects to it) with a "Manage…" button, and
has "Save as network location" with an indented "Remember password". The list
and its title are left out while no location is saved ("Manage…" stays). The
password dialog of a mount shows "The saved login was not accepted." when the
saved password was rejected, keeps the user name and offers "Remember password";
when the saved password cannot be decrypted it says so and offers "Forget saved
password".

Cloud storage (S3, Azure Blob; see the [guide](guide/cloud.md)). The type list of
Connect to server ends with "Amazon S3 (or compatible)" and "Azure Blob
Storage" (only those when GVfs has no network backend; the dialog and Network >
Manage network locations… are then still available). A cloud type replaces the
address field with a boxed list: Bucket (optional) (S3) or Storage account and
Container (optional) (Azure; a tooltip says that empty means the whole
account), Folder (optional), an "Advanced" expander (Endpoint (optional), and
for S3 Region (optional) and the "Path-style addressing" switch), Credentials
(Access key, Anonymous (public data), Use environment), and for Access key the
Access key ID (S3) and the secret ("Secret access key", or "Account key or SAS
token" for Azure, with a peek button). Connect validates the fields (the
problem appears under the list and marks the row), lists the bucket once
("Connecting…", then "Connection failed: <reason>"), and on success opens it in
the panel; with "Save as network location" it is saved, with "Remember
password" its secret goes to the credential store. In the edit form the
protocol drop-down has the same two types; choosing one hides Host and Port,
adds a Storage group with the rows above and shows Access key ID, Credentials
(Ask every time, Remember secret, Anonymous (public data), Use environment) and
the secret in Login. A saved location that asks for its secret shows a "Secret
required" dialog when it connects. Places lists saved cloud locations under
Network with the `folder-remote-symbolic` icon. The delete confirmation for
folders of a bucket says "Counting the objects to delete…", then "This deletes
N objects in total, everything under the selected folders." Enter on an
object opens the viewer (as F3); the context menu has no Open or Open with for
cloud objects. A location without a bucket or container opens the account
level: its buckets or containers are folders; F7 asks for a name as anywhere
("New folder") and creates one, F8 deletes one after the confirmation;
Rename, New file and copying into it are disabled with the reason.

GUI tests: `tools/test-in-container.sh --ignored --filter cloud_` (an in-memory
bucket: listing, copy in and out, folder delete with the count; an in-memory
account: containers listed, created with F7, entered and left with Up,
deleted with F8, Rename and copying in disabled; Connect to
server and the edit form: fields per type, a failing connection to a closed
loopback port, the secret kept out of the configuration; `LCMD_SHOT_DIR` saves
`cloud-connect-s3-{light,dark}` and `cloud-edit-form-{light,dark}`).

Looking for a keyring asks the user nothing: it only reads whether there is a default
collection, and one that does not exist yet counts as there. The first save creates it
(the desktop's prompt, waited for up to two minutes); removing from a locked one unlocks
it first. A keyring that did not answer the look within three seconds is asked again next
time.

When "Automatic" ends in the settings file (there is no keyring, it refused,
its question was cancelled, or it did not answer), an alert says so
("Password saved in the settings file": Forget password, Keep; one per location
while it is shown). Forget password removes the settings copy and sets the
location back to "Ask". Portable mode says nothing: it never uses a keyring.

GUI tests: `tools/test-in-container.sh --ignored --filter network` (the keyring
is disabled in them, so passwords go to the encrypted settings; set
`LCMD_SHOT_DIR` for screenshots of the window and the form, light and dark).
The keyring backend has `--filter keyring`, which runs on a private
`dbus-run-session` bus (a round trip when `gnome-keyring-daemon` is installed,
otherwise the quick fallback; and against a stand-in service, what is created and
unlocked when).

## Background jobs

The jobs indicator at the right end of the header (a spinner and the number of
running or queued jobs, tooltip "Background jobs") opens a list. Each row shows
the job's name and percentage (a flat button), its route on two lines ("From
{name} and 3 more in {folder}", then "To {folder}" or "To the trash"; one line
without a destination; "From the trash: {name}" for Restore; "Left:" and
"Right:" for a synchronization; plugin commands have none), its status (the
current item, "Preparing…", "Paused" or, behind another job, "Waiting in the
queue"), a progress bar, a Show
progress button and a Cancel job button. Show progress (also the row's name)
closes the list and opens that job's progress window with the current progress,
Pause, Cancel and Background; an already shown window is only brought forward.
Only one progress window is shown at a time: showing another job's window
replaces it. A transfer that has got nowhere for 5 s shows "Elapsed … · Still
waiting for {server}…" (without a name when the source and the destination give
none) instead of its speed and ETA, until data moves again
(`operations/stall.rs`; time spent in a question does not count). The command "Show background jobs" (`app.show-jobs`, Ctrl+Shift+J,
rebindable) shows the progress of the only job, opens the list when there are
several and says so in a toast when there are none. A finishing job closes its
window as before; hidden jobs report through the usual completion notices. The
rows are updated in place; the list is rebuilt only when a job starts, ends,
pauses or leaves the queue. GUI test:
`duplicates_tests::a_background_job_comes_back_from_the_job_list_and_the_command`.

Names are shortened in their middle and folders at their start
("…/Projects/2026"), and the lines wrap instead of being cut off, so that the
item, the count and the last folder stay visible and the list fits a 360 px
window. The full paths are in the tooltip and in the accessible description of
the row's button (`operations/job_route.rs`).

Screen readers follow a job through polite announcements (`a11y::announce`,
rules and texts in `operations/announce.rs`, plain logic with unit tests),
only while that job's progress window or the job list is open: the start (or,
when opened late, the percentage), every 10 percent but at most every 4
seconds (a step reached too early is said later, once), each new phase once,
pause and resume, the wait for an answer, and the end with the summary toast's
text. The progress bar carries the job name as its description and the
percentage with the item count as its value text. GUI tests: `progress_announce_tests` (a made-up job, no window open,
a real copy); under `GTK_A11Y=test` announcements are skipped (the backend
cannot make them) but still recorded for the tests.

In the panels, the status line is announced when the number of marks changes,
and "marked" when the cursor lands on a marked item (`panel/marked_cursor.rs`):
a row cannot carry the state itself. It is said 300 ms after the cursor came to
rest, so that the name is read first and a held arrow key does not say it for
every row; only in the focused panel; not for the key press that itself changed
the marks. GUI test: `marked_announce_tests`.

## Failed and incomplete jobs

A job that fails, or ends with items failed or skipped, says so in a
high-priority notice: what failed and why first, with
item names (very long ones shortened) instead of full paths, then how many
more errors there are and what was skipped. Links of an archive that lead
outside the destination are counted on their own ("2 unsafe links left out
(mtab, shadow)") and listed with their target as the reason; a job keeps the
first 1000 of them and counts the rest. It is announced to a screen reader
whether or not the job was watched. Its **Details** button (also the button of
a system notification) opens a dialog with every failed and skipped item, its
full path and, indented under it, its reason, as selectable text. The first 1000 items are shown,
followed by "and N more"; **Copy text** copies the whole list. Close has the focus
and Escape closes. GUI tests: `failure_details_tests`.

When nothing failed and everything left out of a copy, move or delete is the
user's own answer (Skip, or an action that keeps the file that is there), the
job is not called incomplete: the message is the job's title, such as "Copied
items · 1 skipped (a)", which also heads it in the dialog, and after a move it
has **Undo** instead of **Details** ("Show last problems" still lists the
items). Unpacking and packing from archives are left out of this, as lcmd skips
unsafe members there on its own. GUI test: `conflict_answers_tests`.

"Show last problems" (`app.show-problems`; main menu, palette and a button
under the job list; no default shortcut) opens the same dialog after the notice
is gone. The application keeps the reports of the last five jobs with problems,
in memory only and with at most 20,000 items each (the rest is counted). With
several, "Older report" and "Newer report" step through them ("Report 4 of 5");
the newest is shown first. With none, a toast says so. GUI tests:
`jobs_list_tests`.

## Several windows

The command "New window" (`app.new-window`, Ctrl+N, rebindable; Commands menu)
opens another main window (`window/new_window.rs`): its panels start in the
folders the same panels of the window it was opened from show, one tab each,
the same active side and, unless that window is maximized, the same size. Every
window has its own panels, tabs, marks, command line, terminal, layout state and
tool pages. What is the application's and shared: the configuration (a changed
setting applies in all windows), bookmarks, the dialog histories (copy, unpack
and pack targets, patterns, searches), the job queue with the Undo stack and the
file-system registry. F5 and F6 always use the window's own other panel as the
target; to copy between windows drag a file onto a panel of the other window
(`Interactions::drop_files`, Ctrl copies, Shift moves, the default moves on one
file system). A job's questions and progress open over the window it was started
from. When that window is closed they move to the active main window; this
includes a password or certificate prompt (`dialogs/take_over.rs`: such a
dialog cannot be closed by anything but Escape and its own buttons without
asking whether another window can take the question over; with no other window
it is cancelled). Tools that exist once per window: the command palette, the
network locations manager, multi-rename and the "Open with" chooser open over
the window that asked (a second window can have its own); the duplicates
dialog's last options, the branch views (registered by location in the shared
registry) and the viewer windows' settings refresh are application-wide on
purpose.

The session saves every window (`Session::windows`, `WindowSession`) and the
window closed last (`last_window`). The next start restores only that one, or
all windows with Preferences > General > "Restore all windows at start". The
tracking of open and closed windows is `window/session_windows.rs`; what is
written is decided by `Session::record_quit` (lcmd-core, table-driven tests).
`lcmd --new-window [LOCATION...]` (also forwarded to a running instance) opens a
new window, see `application::open_request`. GUI tests:
`window/tests/new_window_tests.rs` (the command and its default key, F5 and a
drop between two windows, restoring two windows with the setting and only the
last closed one without, `--new-window` handled by a running instance, the
password and certificate prompt moving to the other window). The forwarding of
the command line between two processes is `GApplication`'s and is not run in
the tests; the handler it calls is.

The command "Quit lcmd" (`app.quit`, Ctrl+Shift+Q, rebindable; end of the main
menu; Ctrl+Q is Quick view) closes every window (`window/quit.rs`). Its key also
works with the focus in the embedded terminal or a text field. When jobs
are running or queued, a program runs in a terminal panel, a compare view has
unsaved edits or a properties dialog has unapplied changes, one question for the whole application lists what would
be lost ("Cancel", "Quit"); Cancel leaves everything open. While it is open the
question follows the jobs: the number is kept up to date, and when the last one
ends and nothing else is left to lose, it closes and does what was asked (so a
logout goes on). A job that failed, left something out with errors, or has
results to show (checksums, a joined file that does not match, a plugin's
answer) keeps it open and is named in it. Quit answers open
job questions with "abort", cancels the jobs and waits for them to stop (at
most 10 seconds), closes the tool windows and quits with the main windows
open, so that all of them are saved. A desktop logout that closes the windows
(KDE Plasma) saves and asks as this does.

GNOME logs out without closing the windows, so while this question would have
something to say, lcmd holds a logout inhibitor (`window/logout.rs`,
`gtk_application_inhibit` with the logout flag only, never suspend or idle; GTK
talks to the session manager or to the Inhibit portal). GNOME then names lcmd
and the sentences of the question (cut off after one line) in its logout dialog,
which still logs out by itself when its countdown ends. One inhibitor for the application: taken
when something has lasted about a second, reworded as it changes and given back
when nothing is left. It follows the jobs, the output of the terminals (which is
how a program is seen to start and end; nothing polls) and the unsaved and
unapplied edits. Without a session manager it has no effect, and on Windows none
is taken. lcmd registers with the session manager; when the session ends all the
same ("Log Out", or the countdown), GTK ends the application without a question: the
session is saved, the jobs are cancelled and waited for (at most 10 seconds) so
that they remove their unfinished files. GNOME gives an application about five
seconds before it kills it: a write that takes longer, such as the last one to a
slow disk, leaves the partial file, which the next start removes. SIGTERM and SIGHUP (not one
ignored with `nohup`) save the session, cancel the jobs and quit without a
question; a second signal ends lcmd at once (`window/signals.rs`, not on
Windows).

A shutdown that asks nobody is delayed: while jobs run, lcmd also holds a
"delay" lock of systemd-logind (`window/shutdown.rs`), taken and given back with
the inhibitor. At `PrepareForShutdown` the jobs are cancelled and waited for (at
most 4.5 seconds, logind waits 5 by default), then the lock goes back. Never a
"block" lock. Without logind nothing happens. GUI tests:
`window/tests/shutdown_tests.rs`.

While lcmd runs, a change of what the session keeps is written at most 5 minutes
later (`window/session_autosave.rs`), so a crash or `kill -9` loses no more than
that. Nothing is written, and no timer runs, when nothing changed.

Closing the last main window (close button, Alt+F4, the desktop's window menu)
quits lcmd, so it asks the same question and does the same. That covers a
compare view or window anywhere: tool windows do not keep lcmd running.
Closing one of several windows leaves the jobs running and asks ("Close this
window?") only about the program in its terminal and unsaved edits of a compare
view inside that window; a compare window of its own stays and keeps its own
"Save changes?" question. Agreeing ends that terminal.

A terminal counts when something runs besides its shell
(`Terminal::running_program`): on Linux when the foreground process group of the
pty is not the shell's (so not for a background job, or a shell that ended), on
Windows when the shell has a child process while its integration says that a
command runs. The line names the program (`/proc/<pid>/comm`), never its
arguments; with several terminals (one per window) it counts them. Looking it up
reads no file of a disk or server. A terminal is otherwise only replaced when
its shell has ended, and hiding the pane keeps it, so nothing else asks.
SIGTERM and SIGHUP end without a question, as with jobs.
With nothing to lose a window closes at once.

libadwaita answers a close request of a window with a dialog open by closing
that dialog first. So: unapplied properties ask with their own "Discard?"
question; a job's question moves to another window (a second press then closes
the window), and over the last window it stays and the quit question opens on
top of it; the quit question itself stays when the window is closed again
(Escape and Cancel cancel it).

GUI tests: `window/tests/quit_tests.rs`, `window/tests/close_tests.rs`,
`window/tests/terminal_quit_tests.rs`, `window/tests/logout_tests.rs` and
`tools/tests/compare_commands_tests.rs`.

### Locked tabs and moving tabs between windows

`TabState::lock` (`TabLock`: `Unlocked`, `Fixed`, `Roaming`) and `lock_home`
(the folder a `Roaming` tab returns to) are saved per tab in `SessionTab`
(`lock`, `lock_home`; old sessions have neither and load unlocked; the obsolete
`locked` key is still dropped). The rule is in the reducer
(`store/navigate.rs::divert_from_locked`): Navigate, GoParent, Back, Forward,
HistoryJump and OpenAt without a new tab, on the active tab of a `Fixed` lock,
first open an unlocked copy of the tab (with its history, so Back in the copy
leads to the locked folder) next to it, and the navigation happens in the copy.
A navigation to the folder itself, a refresh, a Back without history and the
system's own `NavigateTab` (a drive that was unmounted) do not open a tab. A
`Roaming` tab navigates freely and `SelectTab` returns it to `lock_home`. New
tabs made from a locked one (New tab, Open in new tab) are not locked. A
locked tab is not closed (`CloseTab` does nothing on it; the app explains it
with a notice, `close_tab_or_explain`, because Ctrl+W, a middle click and the
close button should say why, and a confirmation dialog for a tab the user locked
on purpose would only be noise). A deleted folder leaves the locked tab on its
error page; the way out is a new tab (GoParent) or unlocking it.

The lock is the indicator icon of the tab's `AdwTabPage` (a closed padlock,
`changes-prevent-symbolic`, for `Fixed`; an open one, `changes-allow-symbolic`,
for `Roaming`) with the kind as its tooltip. The tab's context menu
(`window/tab_windows.rs`, `AdwTabView::setup-menu`; it selects the tab first,
the commands act on the active tab) has lock, unlock, move and close. Commands:
`panel.lock-tab` (Ctrl+Shift+L), `panel.lock-tab-roaming` (Alt+Shift+L),
`panel.move-tab-new-window` (Ctrl+Shift+N) and `panel.move-tab-other-window`
(Alt+Shift+N; the next open window, the same side, at the end).
Move to a new window with the only tab of a panel shows why and opens nothing;
dragging that tab out of the window still moves it.

A tab moves between windows by state: `Msg::DetachTab` in the source window and
`Msg::AdoptTab` in the target (tab ids are per window, so the adopted tab gets a
new one; its folder is listed again, history, sort, view mode, marks and lock
stay). A page dropped on another window's tab bar arrives there as a page of
another window (`page-attached` after the `page-detached` that
`tab_windows::remember_detached` noted): the page is closed again and the tab
moved by state. A page dropped outside every window emits `create-window`; its
handler returns nothing, so the page stays, and moves the tab to a new window
after the drag. GUI tests: `window/tests/locked_tab_tests.rs` (both kinds, Ctrl+W
and the close button, the restart, the commands, `AdwTabView::transfer_page`
between two windows as the drop, `create-window` as the drop outside); the
reducer rules are table-driven in `store/locked_tab_tests.rs`. A real drag with
the mouse between two windows needs a window manager, so it is checked by hand.

## Command palette

Ctrl+Shift+P (Commands > Command palette, command `app.command-palette`, rebindable
like any other) opens a palette in the top centre of the main window, in the style
of VS Code. It is an in-window overlay, not a separate dialog, and is modal: a click
outside it closes it.

- The list holds every command of the registry that the menus, toolbar and Shortcuts
  screen use (except the palette itself). A row shows the command name, its
  category and its first key binding; Check and radio commands (Show > Toolbar,
  layouts, Show only left/right) show a check mark when on, and running them toggles
  or selects them.
- Typing filters with a case-insensitive subsequence match on the name, falling
  back to "category name". Matches at the start of the name or of a word, and runs
  of consecutive letters, rank higher; matched letters are bold and underlined.
  Spaces in the filter are ignored.
- Similar terms (Preferences > Keyboard > "Find commands by similar terms", config
  key `command_palette.similar_terms`, on by default): commands are also found by
  synonyms from other programs ("settings", "config" or "options" find Preferences,
  "mkdir" finds New folder, "rm" finds Delete) and, in a language other than English,
  by their English names and English terms. Ranking tiers, best first: the whole name
  typed exactly; the subsequence match on the name (above); the English name; a search
  term or name word (every typed word must start a word of a term or of the name,
  words of one letter never match terms); the category. A lower tier never outranks
  a higher one. A row found by a term or the English name shows it in dim small text
  before the category (and as the accessible description). The terms are one
  translatable message per command (`commands/palette_terms.rs`, a list separated by
  semicolons that translators extend with local synonyms) plus groups of
  interchangeable words applied to every English title (folder, directory, dir; folders, directories),
  so new commands are found by common synonyms without keywords. Off: only the
  matching above. Read when the palette opens. GUI tests:
  `command_palette_tests::palette_finds_commands_by_similar_terms_and_the_setting_turns_it_off`
  and `palette_in_another_language_also_matches_english_terms_and_titles`.
- With an empty filter the most recently run commands come first (marked with a
  clock icon), then all commands in registry order. The list is kept in the
  `command_palette_recent` config key (at most 8, most recent first).
- Up/Down move the selection, Page Up/Down move by 8 rows, Ctrl+Home/Ctrl+End jump to
  the ends; focus never leaves the filter box (Home/End and Left/Right still edit the text,
  Tab does nothing). Enter or a click runs the
  selected command; Escape closes the palette. Either way focus returns to the
  widget that had it, so the command acts on the panel you were in.
- Commands that cannot do anything right now are greyed out and are not run by
  Enter or a click: file operations without a file under the cursor or marked,
  Back/Forward without history, Close tab with a single tab, Reopen tab with nothing
  closed.

## Diagnostics and the input method option

- Preferences > General ends with a "Diagnostics" group holding "Keep a
  diagnostic log" (`general.diagnostic_log`, a machine setting); turning it on
  starts the log at once, off closes it. `--diagnostics` and
  `LCMD_DIAGNOSTICS=1` do the same for one run. Windows, dialogs and focus
  moves are noted by type name only (`diagnostics/watch.rs`: the toplevel
  list, `AdwApplicationWindow::dialogs`, the focus widget of each window);
  commands are noted where the action handler runs (`commands/shortcuts.rs`),
  jobs where `Operations::event` receives their state. Test:
  `diagnostics::tests::diagnostics_tests` (the log of a run with a command and a
  dialog holds the breadcrumbs and no path of the test).
- Preferences > Keyboard > "Use the system input method (IME)"
  (`general.native_input`) is offered on Windows only. Off, or with
  `--no-native-input` / `LCMD_NATIVE_INPUT=0`, `window/input_method.rs` sets
  `gtk-im-module` to `gtk-im-context-simple` before the first window (applies
  after a restart). On Unix, GTK prefers `GTK_IM_MODULE` to that setting, so
  lcmd first starts itself again without the variable (`exec`, before GTK and
  D-Bus) and hands the value back to child processes (`host_env.rs`). Tests:
  `no_native_input_selects_the_simple_input_method`,
  `turning_native_input_off_leaves_gtk_im_module_out`.
- Busy drives: lcmd answers the mount operation's `show-processes` itself
  (`places/busy.rs`) with one alert dialog. Test:
  `a_busy_drive_asks_in_lcmds_dialog_and_names_the_programs`.
- Space activates the focused row in a popover only with
  `dialogs/popover_keys.rs` (an open popover's grab keeps the key from the
  window's Space binding): call it for every popover with switch or combo
  rows.
