//! Which of the applications GIO lists on Windows are worth offering in
//! "Open with".
//!
//! GIO's Windows backend lists everything the registry and the package
//! manager know about, and most of it cannot open a file: every UWP package
//! entry point (Windows feature packs, the account dialog, several copies of
//! the Store and of the App Installer), `rundll32` "print" verbs of the shell,
//! registry keys whose command is a placeholder (`"%1"`), executables inside
//! `WindowsApps` that only run through their package, and the same program
//! once for its `.exe` and once for its package. [`usable_apps`] keeps the
//! real, launchable applications and gives each a display name.
//!
//! Pure string and path logic (the existence check is a parameter), so it is
//! tested on every platform; the GIO adapter applies it on Windows only.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};

/// What GIO says about one application.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppDescription {
    /// GIO's id: a registry key or program path for classic applications,
    /// `PackageFamilyName!AppId` for UWP ones.
    pub id: String,
    /// The display name GIO derived (a program path when the registry gives
    /// no friendly name).
    pub name: String,
    /// The command line; `None` for UWP entries, which have none.
    pub commandline: Option<String>,
    /// The file name extensions the application declares (`.txt`), as far as
    /// GIO knows them.
    pub extensions: Vec<String>,
}

/// An application worth listing: its index in the input and the name to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsableApp {
    pub index: usize,
    pub name: String,
}

/// Whether GIO's application id is the app user model ID of a packaged (Store)
/// application: `PackageFamilyName!AppId`, where the family name ends in `_` and
/// the publisher's hash. Classic programs have a registry key or a path.
#[must_use]
pub fn is_packaged_id(id: &str) -> bool {
    id.split_once('!').is_some_and(|(family, app)| {
        !app.is_empty() && family.contains('_') && !family.contains(['\\', '/', '%'])
    })
}

/// The applications of `apps` that can open a file with `extension` (with its
/// dot, any case; `None` for a file without one), in their order, without
/// duplicates (same program, same display name).
///
/// `exists` says whether a program file exists; it is called with the path as
/// written in the command line.
#[must_use]
pub fn usable_apps(
    apps: &[AppDescription],
    extension: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
) -> Vec<UsableApp> {
    let extension = extension.map(str::to_lowercase);
    let mut seen_programs: HashSet<String> = HashSet::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut result = Vec::new();
    for (index, app) in apps.iter().enumerate() {
        let Some((name, program)) = describe(app, extension.as_deref(), exists) else {
            continue;
        };
        let name_key = name.to_lowercase();
        let program_key = program.map(|program| program.to_lowercase());
        if seen_names.contains(&name_key)
            || program_key
                .as_ref()
                .is_some_and(|program| seen_programs.contains(program))
        {
            continue;
        }
        seen_names.insert(name_key);
        if let Some(program) = program_key {
            seen_programs.insert(program);
        }
        result.push(UsableApp { index, name });
    }
    result
}

/// The name and the program (`None` for a package) of an application that
/// passes the checks.
fn describe<'a>(
    app: &'a AppDescription,
    extension: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
) -> Option<(String, Option<String>)> {
    match app.commandline.as_deref().map(str::trim) {
        None | Some("") => {
            // A package entry point: only one that declares the file's type
            // can open it (the others are system components).
            let extension = extension?;
            let declares = app
                .extensions
                .iter()
                .any(|declared| declared.eq_ignore_ascii_case(extension));
            let name = app.name.trim();
            (declares && !name.is_empty() && !is_store_name(name)).then(|| (name.to_owned(), None))
        }
        Some(command) => {
            let program = program_of(command)?;
            if !is_launchable(&program, command, exists) {
                return None;
            }
            let name = display_name(app, &program)?;
            Some((name, Some(program)))
        }
    }
}

fn has_extension(file: &str, extensions: &[&str]) -> bool {
    std::path::Path::new(file)
        .extension()
        .is_some_and(|found| extensions.iter().any(|ext| found.eq_ignore_ascii_case(ext)))
}

fn is_store_name(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("windows store")
        || name.contains("microsoft store")
        || name.contains("look for an app")
}

/// The program of a Windows command line: the quoted part, or the text up to
/// the first `.exe`/`.com` (paths hold spaces, unquoted), or the first word.
fn program_of(command: &str) -> Option<String> {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].to_owned());
    }
    let lower = command.to_lowercase();
    for suffix in [".exe", ".com"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(suffix) {
            let end = from + found + suffix.len();
            if lower[end..].is_empty() || lower[end..].starts_with(char::is_whitespace) {
                return Some(command[..end].to_owned());
            }
            from = end;
        }
    }
    command.split_whitespace().next().map(str::to_owned)
}

/// A registered command line of Windows, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredCommand {
    pub program: String,
    /// The arguments with [`FILE`] where the file goes. There is always one:
    /// a command without a placeholder gets the file last, as GIO does it.
    pub arguments: Vec<String>,
    /// The path of the program has spaces and no quotes. `CreateProcess` finds
    /// the program by trying, and so does the shell; GIO stops at the first
    /// space and cannot start it.
    pub unquoted_program: bool,
}

/// Stands for the file in [`RegisteredCommand::arguments`]; the placeholder of
/// the file associations.
pub const FILE: &str = "%f";

impl RegisteredCommand {
    /// Takes apart a command line as the registry has it: `%1`, `%L` and `%V`
    /// are the file, the other placeholders of the shell (`%*`, `%2`, ...) have
    /// no value and are dropped.
    #[must_use]
    pub fn parse(command: &str) -> Option<Self> {
        let command = command.trim();
        let program = program_of(command)?;
        let quoted = command.starts_with('"');
        let rest = command.get(program.len() + if quoted { 2 } else { 0 }..)?;
        let mut arguments: Vec<String> = split_arguments(rest)
            .iter()
            .filter_map(|argument| {
                let filled = with_file(argument);
                (!filled.is_empty() || argument.is_empty()).then_some(filled)
            })
            .collect();
        if !arguments.iter().any(|argument| argument.contains(FILE)) {
            arguments.push(FILE.to_owned());
        }
        Some(Self {
            unquoted_program: !quoted && program.contains(' '),
            program,
            arguments,
        })
    }

    /// The arguments for `file`. Each stays one argument, whatever the name is.
    #[must_use]
    pub fn arguments_for(&self, file: &OsStr) -> Vec<OsString> {
        self.arguments
            .iter()
            .map(|argument| {
                let mut filled = OsString::new();
                for (index, part) in argument.split(FILE).enumerate() {
                    if index > 0 {
                        filled.push(file);
                    }
                    filled.push(part);
                }
                filled
            })
            .collect()
    }

    /// The command as a file association or a launch rule stores it on Windows,
    /// where a backslash is an ordinary character. `None` when an argument
    /// cannot be written there.
    #[must_use]
    pub fn association(&self) -> Option<String> {
        let words: Option<Vec<String>> = std::iter::once(&self.program)
            .chain(&self.arguments)
            .map(|word| {
                if !word.is_empty()
                    && !word.contains(|c: char| c.is_whitespace() || c == '\'' || c == '"')
                {
                    Some(word.clone())
                } else if !word.contains('"') {
                    Some(format!("\"{word}\""))
                } else {
                    (!word.contains('\'')).then(|| format!("'{word}'"))
                }
            })
            .collect();
        words.map(|words| words.join(" "))
    }
}

/// Splits the arguments of a Windows command line: double quotes group, and a
/// backslash before one makes it an ordinary character.
fn split_arguments(line: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current: Option<String> = None;
    let mut quoted = false;
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' if characters.peek() == Some(&'"') => {
                current.get_or_insert_default().push('"');
                characters.next();
            }
            '"' => {
                quoted = !quoted;
                current.get_or_insert_default();
            }
            space if space.is_whitespace() && !quoted => arguments.extend(current.take()),
            other => current.get_or_insert_default().push(other),
        }
    }
    arguments.extend(current);
    arguments
}

/// `argument` with the placeholders of the shell turned into [`FILE`] or
/// removed.
fn with_file(argument: &str) -> String {
    let mut result = String::new();
    let mut characters = argument.chars().peekable();
    while let Some(character) = characters.next() {
        let placeholder = characters.peek().copied().filter(|_| character == '%');
        match placeholder {
            Some('1' | 'l' | 'L' | 'v' | 'V') => result.push_str(FILE),
            Some('*' | '0' | '2'..='9') => {}
            _ => {
                result.push(character);
                continue;
            }
        }
        characters.next();
    }
    result
}

fn is_launchable(program: &str, command: &str, exists: &dyn Fn(&str) -> bool) -> bool {
    let lower = program.to_lowercase().replace('/', "\\");
    let file = lower.rsplit('\\').next().unwrap_or(&lower);
    let command_lower = command.to_lowercase();
    // Placeholders and unresolved variables are not programs.
    if program.contains('%') || program.is_empty() {
        return false;
    }
    if !has_extension(file, &["exe", "com"]) {
        return false;
    }
    // Shell verbs run through rundll32 (print, preview, ...); a package's
    // own executables only start through the package.
    if file == "rundll32.exe" || lower.contains("\\windowsapps\\") {
        return false;
    }
    // "Print to", "Open with" helpers and the Store's search pseudo-handler.
    if command_lower.contains("ms-windows-store:")
        || command_lower.contains("/pt ")
        || command_lower.contains("%2")
        || command_lower.contains("openwith.exe")
    {
        return false;
    }
    exists(program)
}

/// The name to show: GIO's name unless that is only the program's path or
/// file name, then the program's name without `.exe`, with a capital.
fn display_name(app: &AppDescription, program: &str) -> Option<String> {
    let name = app.name.trim();
    let program_file = program.rsplit(['\\', '/']).next().unwrap_or(program);
    let derived = name.is_empty()
        || name.contains(['\\', '/'])
        || name.eq_ignore_ascii_case(program_file)
        || name.eq_ignore_ascii_case(&app.id)
        || has_extension(name, &["exe", "dll"]);
    if !derived {
        return (!is_store_name(name)).then(|| name.to_owned());
    }
    let stem = program_file
        .rsplit_once('.')
        .map_or(program_file, |(stem, _)| stem);
    if stem.is_empty() {
        return None;
    }
    // "NOTEPAD", "notepad" -> "Notepad"; "WinRAR" stays.
    let stem = if stem.chars().any(char::is_lowercase) && stem.chars().any(char::is_uppercase) {
        stem.to_owned()
    } else {
        stem.to_lowercase()
    };
    let mut chars = stem.chars();
    let first = chars.next()?;
    Some(if stem.chars().any(char::is_uppercase) {
        stem.clone()
    } else {
        format!("{}{}", first.to_uppercase(), chars.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classic(id: &str, name: &str, command: &str) -> AppDescription {
        AppDescription {
            id: id.into(),
            name: name.into(),
            commandline: Some(command.into()),
            extensions: Vec::new(),
        }
    }

    fn package(id: &str, name: &str, extensions: &[&str]) -> AppDescription {
        AppDescription {
            id: id.into(),
            name: name.into(),
            commandline: None,
            extensions: extensions.iter().map(|e| (*e).to_owned()).collect(),
        }
    }

    fn present(path: &str) -> bool {
        !path.contains("Missing")
    }

    fn names(apps: &[AppDescription], extension: Option<&str>) -> Vec<String> {
        usable_apps(apps, extension, &present)
            .into_iter()
            .map(|app| app.name)
            .collect()
    }

    /// Entries as GIO listed them on Windows 11 (a test machine).
    fn listed() -> Vec<AppDescription> {
        vec![
            classic(
                "notepad.exe",
                "notepad.exe",
                "C:\\WINDOWS\\system32\\NOTEPAD.EXE %1",
            ),
            package(
                "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
                "Notepad",
                &[".txt", ".log"],
            ),
            classic(
                "C:\\WINDOWS\\System32\\shimgvw.dll",
                "C:\\WINDOWS\\System32\\shimgvw.dll",
                "rundll32.exe C:\\WINDOWS\\system32\\shimgvw.dll,ImageView_PrintTo /pt \"%1\" \"%2\" \"%3\" \"%4\"",
            ),
            classic(
                "C:\\Program Files\\WindowsApps\\Microsoft.Paint_11.2609.441.0_x64__8wekyb3d8bbwe\\PaintApp\\mspaint.exe",
                "C:\\Program Files\\WindowsApps\\Microsoft.Paint_11.2609.441.0_x64__8wekyb3d8bbwe\\PaintApp\\mspaint.exe",
                "\"C:\\Program Files\\WindowsApps\\Microsoft.Paint_11.2609.441.0_x64__8wekyb3d8bbwe\\PaintApp\\mspaint.exe\" \"%1\"",
            ),
            package(
                "Microsoft.Paint_8wekyb3d8bbwe!App",
                "Paint",
                &[".png", ".jpg"],
            ),
            classic("%1", "%1", "\"%1\" %*"),
            classic(
                "C:\\Program Files\\WinRAR\\WinRAR.exe",
                "C:\\Program Files\\WinRAR\\WinRAR.exe",
                "\"C:\\Program Files\\WinRAR\\WinRAR.exe\" \"%1\"",
            ),
            package(
                "Microsoft.Windows.CloudExperienceHost_cw5n1h2txyewy!App",
                "Your account",
                &[],
            ),
            package(
                "MicrosoftWindows.Client.CBS_cw5n1h2txyewy!Global.ActionUI",
                "Windows Feature Experience Pack",
                &[],
            ),
            package(
                "Microsoft.WindowsStore_8wekyb3d8bbwe!StoreCLI",
                "Microsoft Store",
                &[],
            ),
            package(
                "Microsoft.WindowsStore_8wekyb3d8bbwe!StoreDesktopExtension",
                "Microsoft Store",
                &[".txt"],
            ),
        ]
    }

    #[test]
    fn a_text_file_is_offered_notepad_once() {
        // The classic stub and the package are the same application.
        let all = names(&listed(), Some(".TXT"));
        assert_eq!(all.iter().filter(|name| *name == "Notepad").count(), 1);
        assert_eq!(all, ["Notepad", "WinRAR"]);
    }

    #[test]
    fn an_image_is_offered_paint_in_the_order_of_the_list() {
        assert_eq!(
            names(&listed(), Some(".png")),
            ["Notepad", "Paint", "WinRAR"]
        );
    }

    #[test]
    fn a_file_without_an_extension_gets_only_real_programs() {
        assert_eq!(names(&listed(), None), ["Notepad", "WinRAR"]);
    }

    #[test]
    fn packages_without_the_type_the_account_entry_and_store_copies_are_dropped() {
        let all = names(&listed(), Some(".txt"));
        for junk in [
            "Your account",
            "Windows Feature Experience Pack",
            "Microsoft Store",
        ] {
            assert!(!all.iter().any(|name| name == junk), "{junk} listed");
        }
    }

    #[test]
    fn verbs_placeholders_and_package_executables_are_not_applications() {
        let apps = [
            classic(
                "a",
                "Viewer",
                "rundll32.exe shimgvw.dll,ImageView_Fullscreen %1",
            ),
            classic("b", "Printer", "\"C:\\Tools\\print.exe\" /pt \"%1\" \"%2\""),
            classic("c", "Percent", "\"%1\" %*"),
            classic("d", "Script", "C:\\Tools\\run.cmd %1"),
            classic("e", "Gone", "\"C:\\Missing\\gone.exe\" %1"),
            classic(
                "f",
                "Store",
                "\"C:\\Windows\\System32\\OpenWith.exe\" ms-windows-store://pdp",
            ),
        ];
        assert_eq!(names(&apps, Some(".txt")), Vec::<String>::new());
    }

    #[test]
    fn a_registered_command_is_taken_apart() {
        let parse = |line: &str| RegisteredCommand::parse(line).unwrap();
        let player = parse(r"C:\Program Files (x86)\Player\player.exe /Play %1");
        assert_eq!(player.program, r"C:\Program Files (x86)\Player\player.exe");
        assert_eq!(player.arguments, ["/Play", "%f"]);
        assert!(player.unquoted_program);
        let quoted = parse(r#""C:\My Tools\a.exe" --file="%L" "two words" %2 %*"#);
        assert_eq!(quoted.program, r"C:\My Tools\a.exe");
        assert_eq!(quoted.arguments, ["--file=%f", "two words"]);
        assert!(!quoted.unquoted_program);
        // Without a placeholder the file comes last.
        assert_eq!(parse(r"C:\a.exe /x").arguments, ["/x", "%f"]);
        assert!(!parse(r"C:\a.exe %1").unquoted_program);
        assert_eq!(
            split_arguments(r#" a "" "b \"c\"" C:\d\ "#),
            ["a", "", "b \"c\"", r"C:\d\"]
        );
    }

    #[test]
    fn a_file_name_stays_one_argument() {
        let command = RegisteredCommand::parse("C:\\My Tools\\a.exe /x --f=%1 %1").unwrap();
        for name in ["a b", "x --delete %1 \" %f", "100%"] {
            assert_eq!(
                command.arguments_for(name.as_ref()),
                [
                    "/x".into(),
                    format!("--f={name}").into(),
                    OsString::from(name)
                ]
            );
        }
    }

    #[test]
    fn a_registered_command_becomes_an_association() {
        let association =
            |line: &str| RegisteredCommand::parse(line).and_then(|parsed| parsed.association());
        for (line, expected) in [
            (
                r"C:\Program Files\P\p.exe /Play %1",
                r#""C:\Program Files\P\p.exe" /Play %f"#,
            ),
            (r"C:\W\NOTEPAD.EXE %1", r"C:\W\NOTEPAD.EXE %f"),
            (
                r#""C:\P\p.exe" "--open file=%1""#,
                r#"C:\P\p.exe "--open file=%f""#,
            ),
            (r#"C:\P\p.exe "\"%1\"""#, r#"C:\P\p.exe '"%f"'"#),
        ] {
            assert_eq!(association(line).as_deref(), Some(expected), "{line}");
        }
        assert_eq!(association(r#"C:\P\p.exe "\"it's\" %1""#), None);
    }

    #[test]
    fn unquoted_paths_with_spaces_are_found() {
        let apps = [classic(
            "w",
            "Windows Media Player Legacy",
            "C:\\Program Files (x86)\\Windows Media Player\\wmplayer.exe /Play %1",
        )];
        let seen: std::cell::RefCell<Vec<String>> = std::cell::RefCell::default();
        let record = |path: &str| {
            seen.borrow_mut().push(path.to_owned());
            true
        };
        let usable = usable_apps(&apps, Some(".mp3"), &record);
        assert_eq!(usable.len(), 1);
        assert_eq!(
            seen.borrow().as_slice(),
            ["C:\\Program Files (x86)\\Windows Media Player\\wmplayer.exe"]
        );
    }

    #[test]
    fn package_ids_are_told_from_classic_programs() {
        assert!(is_packaged_id("Microsoft.Paint_8wekyb3d8bbwe!App"));
        assert!(is_packaged_id(
            "microsoft.zunemusic_8wekyb3d8bbwe!microsoft.zunemusic"
        ));
        for id in [
            "notepad.exe",
            "MSEdge",
            r"C:\Tools_1\wow!\edit.exe",
            "org.gnome.TextEditor.desktop",
            "Family_hash!",
            "",
        ] {
            assert!(!is_packaged_id(id), "{id}");
        }
    }

    #[test]
    fn names_that_are_paths_become_the_program_name() {
        let apps = [
            classic(
                "C:\\Windows\\Explorer.exe",
                "C:\\Windows\\Explorer.exe",
                "C:\\Windows\\Explorer.exe",
            ),
            classic(
                "iexplore.exe",
                "iexplore.exe",
                "\"C:\\Program Files\\Internet Explorer\\iexplore.exe\" %1",
            ),
            classic("k", "Microsoft Edge", "\"C:\\Edge\\msedge.exe\""),
        ];
        assert_eq!(
            names(&apps, None),
            ["Explorer", "Iexplore", "Microsoft Edge"]
        );
    }

    #[test]
    fn the_same_program_or_name_is_listed_once_in_the_given_order() {
        let apps = [
            classic("one", "Editor", "\"C:\\Apps\\edit.exe\" %1"),
            classic("two", "Other name", "\"c:\\apps\\EDIT.exe\" --new %1"),
            classic("three", "editor", "\"C:\\Apps\\other.exe\" %1"),
            classic("four", "Fine", "\"C:\\Apps\\fine.exe\" %1"),
        ];
        let usable = usable_apps(&apps, None, &present);
        let kept: Vec<_> = usable
            .iter()
            .map(|app| (app.index, app.name.as_str()))
            .collect();
        assert_eq!(kept, [(0, "Editor"), (3, "Fine")]);
    }

    #[test]
    fn store_pseudo_entries_are_dropped_even_for_a_declared_type() {
        let apps = [
            package("s!1", "Microsoft Store", &[".zzz"]),
            package("s!2", "Open with Windows Store", &[".zzz"]),
            package("s!3", "Look for an app in the Store", &[".zzz"]),
            package("p!1", "Fine Package", &[".ZZZ"]),
        ];
        assert_eq!(names(&apps, Some(".zzz")), ["Fine Package"]);
    }
}
