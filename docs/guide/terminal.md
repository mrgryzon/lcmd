# Command line and terminal

lcmd has a command line and a real terminal inside the window, on Linux and on
Windows. Both use the same shell: type a command, and it runs in the folder you
are looking at.

![The terminal pane below the panels](../screenshots/terminal.png)

- [The command line](#the-command-line)
- [`cd` moves the panel](#cd-moves-the-panel)
- [Showing the output](#showing-the-output)
- [The terminal](#the-terminal), [shells](#which-shell),
  [WSL](#wsl-distributions-on-windows) and [colours](#colours)
- [Platform notes](#platform-notes)

## The command line

The command line is a one-line field under the panels. It is hidden until you
need it. Its commands run in a shell in the background.

| Key | What it does |
|---|---|
| **Ctrl+E** | Show the command line and put the cursor in it |
| **Enter** | Run what you typed in the shell, in the **active panel's folder** |
| **Esc** | Go back to the panel |
| **Up**, **Down** | Walk through the commands you ran before |
| **Ctrl+Enter** | Put the **name** of the file under the cursor into the command line |
| **Ctrl+Shift+Enter** | Put its **full path** there |

Show > Command line keeps the command line visible. Hover over it: the tooltip
tells you in which folder a command would run.

After a command runs, the focus goes back to the file list, so you can go on
with the keyboard. To stay in the command line for the next command, turn on
Preferences > Terminal > "Keep focus in command line after running a command"
(`terminal.keep_command_line_focus`). After a `cd` to a folder that does not
exist, the focus always stays, so you can correct it.

**Inserting names.** In the panel, **Ctrl+Enter** adds the name at the end of
what is already typed, in quotes where your shell needs them, followed by a
space. So you can build a command with the files you point at:

```text
1. Type:                  tar czf backup.tgz
2. Cursor on "My Photos", Ctrl+Enter:
                          tar czf backup.tgz 'My Photos' 
3. Cursor on notes.txt, Ctrl+Enter:
                          tar czf backup.tgz 'My Photos' notes.txt 
4. Enter                  runs it in the folder shown in the panel
```

**Ctrl+Shift+Enter** inserts the full path the same way, such as
`/home/me/Documents/notes.txt`, which is handy when the command runs from
another folder.

### Examples

| You type | What happens |
|---|---|
| `ls -l` | Runs in the current folder; the output is in the terminal (**Ctrl+O**) |
| `git status` | The same in a repository |
| `cd /etc` | The active panel goes to `/etc` (see below) |
| `cd ..` | The panel goes up one folder |
| `cd ~/Projects` | The panel goes to `~/Projects` |
| `cd -` | The panel goes back to the folder it came from |
| `make && ./run` | Several commands work as in any shell |

## `cd` moves the panel

`cd` typed in the command line changes the folder of the **active panel**, not
just of the shell. Relative paths, `..`, `~`, `~/dir`, `-`, no argument (your
home folder) and quoted names work. A folder that does not exist is reported and
nothing changes. On Windows, type paths as they are (`cd C:\Windows`,
`cd \\server\share`): a backslash escapes nothing there, and a path with spaces
needs no quotes.

The other way round works too:

- When you navigate, or switch panels or tabs, the shell follows as soon as it is
  idle at its prompt. While a command runs, it waits.
- A `cd` that you run in the terminal, or inside a longer command, moves the
  active panel (with bash, zsh, fish and PowerShell).

A remote location (a network place or the inside of an archive) cannot be a
shell folder: the shell stays in the last local folder, and the command line
refuses to run commands there.

To stop all this, turn off Preferences > Terminal > "Follow active folder". The
command line then passes `cd` to the shell like any other command.

## Showing the output

A command from the command line runs in the hidden shell. Preferences > Terminal
> "Show terminal after a command line command"
(`terminal.command_line_output`) says what happens when it finishes:

| Choice | The terminal pane below the panels |
|---|---|
| **Show output on error** (default) | Appears when the command ended with an exit status other than 0 |
| **Always show output** | Appears after every command |
| **Don't show output** | Stays hidden; show it with **Ctrl+\`** or **Ctrl+O** |

The pane appears without taking the keyboard focus. A change applies to the next
command. Commands that you type in the terminal do not count, and a `cd` that
lcmd handles itself shows nothing.

Only bash, zsh, fish and PowerShell tell lcmd the exit status. With another shell
(or `cmd` on Windows) lcmd cannot know when a command ends or whether it failed:
"Always show output" shows the pane as soon as the command is sent, and "Show
output on error" never shows it.

## The terminal

The shell of the command line is a full terminal. To see it:

| Key | What it does |
|---|---|
| **Ctrl+O** | Show the shell over the whole window (the header bar stays); **Ctrl+O** again returns to the panels. All keys except Ctrl+O and Ctrl+\` go to the shell meanwhile, including Esc. |
| **Ctrl+\`** | Show or hide a **terminal pane below the panels**; drag the divider to resize it, the height is remembered. |
| **Ctrl+Shift+C**, **Ctrl+Shift+V** | Copy and paste in the terminal |

You type into it like into any terminal program.

**Typical use.** Open the pane with **Ctrl+\`**, browse in the panels and run
commands in the pane. After you open a folder in a panel, the shell is already
there, so `git log`, `make` or `ls` apply to what you see.

### Closing while a program runs

Quitting lcmd, or closing a window, asks first when a program runs in its
terminal: "“rsync” is still running in the terminal and will be stopped." It is
one question together with running file operations and unsaved changes. Only the
program in the foreground counts: a shell at its prompt, and a job you put in
the background with `&`, ask nothing. Only the program's name is shown, never
its arguments.

On Windows, which has no foreground program, lcmd asks when the shell runs a
command that started a program; with a shell of your own choice that lcmd cannot
follow, whenever the shell has started a program that still runs.

### Which shell

On Linux the shell is your `$SHELL`, or `/bin/sh`; in the Flatpak it is Bash.
On Windows it is PowerShell 7 (`pwsh.exe`) if found on `PATH` or in
`Program Files\PowerShell\7`, else Windows PowerShell, else `cmd.exe`
(`%ComSpec%`).

Preferences > Terminal > "Shell" chooses another one: an installed shell from
the list, or "Other…" for any command, with arguments if you need them. The
change applies to terminals started afterwards.

With no arguments of your own, fish, bash and zsh are started so that lcmd can
follow and change the folder without printing a `cd` command. Your configuration
files (such as `~/.bashrc`) are used and not changed. The fish greeting is not shown. Other shells get
a plain `cd` command. PowerShell loads your profile as usual.

### WSL distributions on Windows

With WSL installed, the "Shell" list also offers each distribution, such as
"Ubuntu (WSL)". The terminal then runs that distribution's own login shell.
bash, zsh and fish follow the panel as above; with another shell the panel moves
the shell, but not the other way round.

```toml
[terminal]
shell = "wsl:Ubuntu"
```

What changes while such a shell runs:

- The shell has its own paths. `C:\Users\me` is `/mnt/c/Users/me` there, and a
  folder of the distribution is `\\wsl.localhost\Ubuntu\...` in the panel.
- `cd` in the command line goes to the shell, so type Linux paths there
  (`cd /etc`, `cd ~`). The panel follows.
- **Ctrl+Enter** and **Ctrl+Shift+Enter** insert names and paths as the
  distribution knows them.
- A folder the distribution cannot reach (a network share, a drive it has not
  mounted, another distribution) is said once; the shell stays where it is, and
  the command line refuses to run commands there.
- A distribution that has to start first can take a while to show its prompt.
  What you run meanwhile waits for it.

The command line and the terminal are the only places that use the
distribution. Your own commands, scripts, "Run" and "Open terminal" outside lcmd
stay on the Windows side, with Windows paths; a command set to run in the
terminal panel gets a window of its own instead.

A distribution that was never started is set up first: lcmd starts it plainly,
types nothing into it, and follows it from the next start of the terminal (type
`exit` and open the terminal again). If the chosen distribution is removed, the
terminal says so and starts no other shell.

WSL can hold a drive for as long as a distribution runs, wherever its shell is.
lcmd moves the shell off a drive you eject, but never ends a distribution.

### Colours

By default the terminal is dark in a dark app and light in a light one.
Preferences > Terminal > "Terminal colors" can keep it "Always dark" or "Always
light". The change applies at once; the shell is not restarted.

```toml
[terminal]
shell = "/usr/bin/fish"
color_scheme = "follow"            # "follow", "dark" or "light"
follow_active_directory = true
height = 240                       # the height of the pane, in pixels
keep_command_line_focus = false
command_line_output = "on_error"   # "never", "on_error" or "always"
```

## Platform notes

### Linux and Flatpak

In the Flatpak the shell runs *inside* the sandbox. It sees only what the
sandbox allows (your home folder, but not programs installed on the system).

### Windows

The terminal is built into lcmd and needs Windows 10 version 1809 or later. It
has colours, selection (drag, double click a word, triple click a line),
scrollback (mouse wheel, scrollbar, **Shift+Page Up/Down**, **Shift+Home/End**),
mouse support for full-screen programs and input methods (IME).

The panel follows the folder as on Linux, with three differences:

- When the panel changes folder, lcmd types the command at the idle prompt and
  clears what you had typed there first.
- lcmd treats the shell as busy from your **Enter** until the next prompt, so a
  folder change made meanwhile waits.
- The panel follows the shell to folders on drive letters only. After a `cd` to a
  share in the terminal (`cd \\server\share`) the panel stays where it is: text
  printed in a terminal could otherwise make lcmd contact another computer and
  send it your Windows sign-in.

A folder whose name cannot be quoted safely (control characters; `%` or `"` for
`cmd`) is refused with a message.

Windows does not rename or delete the folder a program works in. PowerShell in
lcmd's terminal does not hold its folder that way: its process works in your
user folder, as in a window opened from the Start menu, so give .NET methods
full paths. `cmd` holds its folder, and the error of a rename or deletion then
says that the terminal is working there.

### Builds without the embedded terminal

**Ctrl+O** and **Ctrl+\`** open an external terminal program in the active local
folder. Preferences > Terminal > "External terminal command" chooses it;
otherwise lcmd tries known terminals. The command line still runs commands; a
notice says when one completed or failed, with its output in the log. The
"Show terminal after a command line command" setting is not offered.
