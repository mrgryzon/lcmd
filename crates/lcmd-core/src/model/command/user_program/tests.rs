use super::*;

fn command(arguments: &[&str]) -> UserCommandConfig {
    UserCommandConfig {
        id: "t".to_owned(),
        program: "tool".to_owned(),
        arguments: arguments.iter().map(|a| (*a).to_owned()).collect(),
        ..UserCommandConfig::default()
    }
}

fn program(arguments: &[&str]) -> UserProgram {
    UserProgram::compile(&command(arguments)).unwrap()
}

fn local(path: &str) -> Location {
    Location::local(path)
}

fn context(cursor: Option<&str>, marked: &[&str]) -> ProgramContext {
    ProgramContext {
        folder: local("/work/active"),
        other_folder: local("/work/other"),
        cursor: cursor.map(local),
        marked: marked.iter().map(|path| local(path)).collect(),
        other_cursor: Some(local("/work/other/theirs.tar.gz")),
    }
}

fn expand(program: &UserProgram, context: &ProgramContext) -> Result<Invocation, ExpandError> {
    program.expand(
        context,
        &BTreeMap::new(),
        "/bin/sh",
        ArgLimits {
            total: 512 * 1024,
            single: 128 * 1024,
        },
    )
}

fn args(invocation: &Invocation) -> Vec<String> {
    invocation
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn placeholders_expand_to_the_documented_values() {
    let p = program(&[
        "{path}",
        "{name}",
        "{stem}",
        "{dir}",
        "{other_dir}",
        "{other_path}",
        "{other_name}",
        "{other_stem}",
        "{{literal}}",
        "x-{name}-{stem}.bak",
    ]);
    let invocation = expand(&p, &context(Some("/work/active/archive.tar.gz"), &[])).unwrap();
    assert_eq!(
        args(&invocation),
        [
            "/work/active/archive.tar.gz",
            "archive.tar.gz",
            "archive.tar",
            "/work/active",
            "/work/other",
            "/work/other/theirs.tar.gz",
            "theirs.tar.gz",
            "theirs.tar",
            "{literal}",
            "x-archive.tar.gz-archive.tar.bak",
        ]
    );
    assert_eq!(invocation.program, "tool");
    assert_eq!(invocation.directory, Path::new("/work/active"));
    assert!(invocation.list_file.is_none());
}

#[test]
fn marked_files_are_separate_arguments_or_the_cursor_file() {
    let p = program(&["--", "{marked}", "{marked_names}"]);
    let marked = expand(
        &p,
        &context(
            Some("/work/active/c"),
            &["/work/active/a b", "/work/active/d"],
        ),
    )
    .unwrap();
    assert_eq!(
        args(&marked),
        ["--", "/work/active/a b", "/work/active/d", "a b", "d"]
    );
    let none = expand(&p, &context(Some("/work/active/c"), &[])).unwrap();
    assert_eq!(args(&none), ["--", "/work/active/c", "c"]);
    let nothing = expand(&p, &context(None, &[])).unwrap_err().to_string();
    assert!(nothing.contains("nothing is marked"), "{nothing}");
}

#[test]
fn the_working_folder_follows_the_setting() {
    let mut config = command(&[]);
    config.working_folder = WorkingFolder::OtherPanel;
    let p = UserProgram::compile(&config).unwrap();
    assert_eq!(
        expand(&p, &context(None, &[])).unwrap().directory,
        Path::new("/work/other")
    );
    config.working_folder = WorkingFolder::Path;
    assert_eq!(
        UserProgram::compile(&config).unwrap_err(),
        UserCommandProblem::NoFolder
    );
    config.folder = "/srv/x".to_owned();
    let p = UserProgram::compile(&config).unwrap();
    assert_eq!(
        expand(&p, &context(None, &[])).unwrap().directory,
        Path::new("/srv/x")
    );
}

#[test]
fn missing_files_and_other_places_are_refused_with_a_message() {
    let p = program(&["{path}"]);
    let message = expand(&p, &context(None, &[])).unwrap_err().to_string();
    assert!(message.contains("no file under the cursor"), "{message}");
    let mut other_place = context(Some("/work/active/a"), &[]);
    other_place.cursor = Some(Location::Remote {
        uri: "sftp://host/a".into(),
    });
    let message = expand(&p, &other_place).unwrap_err().to_string();
    assert!(
        message.contains("sftp://host/a") && message.contains("local"),
        "{message}"
    );
    let mut archive_folder = context(Some("/work/active/a"), &[]);
    archive_folder.folder = Location::Remote {
        uri: "smb://nas/share".into(),
    };
    assert!(expand(&program(&[]), &archive_folder).is_err());
    // A command that uses no file does not need the cursor.
    assert!(expand(&program(&["{dir}"]), &context(None, &[])).is_ok());
}

#[test]
fn bad_templates_are_reported_with_the_argument_number() {
    for (source, needle) in [
        ("{pth}", "unknown placeholder"),
        ("a{", "missing }"),
        ("a}", "unmatched }"),
        ("{ask:}", "prompt"),
        ("x{marked}", "by themselves"),
        ("{marked_names}y", "by themselves"),
    ] {
        match UserProgram::compile(&command(&["ok", source])) {
            Err(UserCommandProblem::Template {
                argument: 2,
                reason,
            }) => {
                assert!(reason.contains(needle), "{source}: {reason}");
            }
            other => panic!("{source}: {other:?}"),
        }
    }
    let mut empty = command(&[]);
    empty.program = "  ".to_owned();
    assert_eq!(
        UserProgram::compile(&empty).unwrap_err(),
        UserCommandProblem::NoProgram
    );
}

#[test]
fn asked_values_are_listed_once_and_inserted() {
    let p = program(&["--name={ask:New name}", "{ask:Mode}", "{ask:New name}"]);
    assert_eq!(p.prompts(), ["New name", "Mode"]);
    let answers = BTreeMap::from([
        ("New name".to_owned(), "a b; $(x)".to_owned()),
        ("Mode".to_owned(), "fast".to_owned()),
    ]);
    let invocation = p
        .expand(
            &context(None, &[]),
            &answers,
            "/bin/sh",
            ArgLimits::system(),
        )
        .unwrap();
    assert_eq!(args(&invocation), ["--name=a b; $(x)", "fast", "a b; $(x)"]);
    assert!(
        p.expand(
            &context(None, &[]),
            &BTreeMap::new(),
            "/bin/sh",
            ArgLimits::system()
        )
        .is_err()
    );
}

/// Names that would hurt a shell or an option parser stay one argument each.
#[test]
fn hostile_names_stay_single_arguments() {
    let names = [
        "with space",
        "quote'single",
        "quote\"double",
        "$(touch pwned)",
        "`touch pwned`",
        "a;b",
        "a&&b",
        "a|b",
        "a>b",
        "*",
        "~",
        "line\nbreak",
        "tab\there",
        "-rf",
        "--option=x",
        "{path}",
        "{{x}}",
        "%PATH%",
    ];
    // A backslash is a separator in Windows paths.
    let mut names = names.to_vec();
    if cfg!(unix) {
        names.push("\\");
    }
    let paths: Vec<String> = names
        .iter()
        .map(|name| format!("/work/active/{name}"))
        .collect();
    let marked: Vec<&str> = paths.iter().map(String::as_str).collect();
    let p = program(&["{marked}", "{marked_names}", "pre-{name}-{stem}"]);
    let invocation = expand(&p, &context(Some(marked[0]), &marked)).unwrap();
    let got = args(&invocation);
    let count = names.len();
    assert_eq!(got.len(), count * 2 + 1);
    assert_eq!(got[..count], paths[..]);
    for (index, name) in names.iter().enumerate() {
        assert_eq!(got[count + index], *name);
    }
    assert_eq!(got[count * 2], "pre-with space-with space");
    // Placeholders inside names are not expanded again.
    assert!(got.contains(&"/work/active/{path}".to_owned()));
}

#[cfg(unix)]
#[test]
fn names_that_are_not_unicode_pass_through() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let bytes = b"/work/active/caf\xe9 \xff.txt".to_vec();
    let location = Location::Local(PathBuf::from(OsString::from_vec(bytes.clone())));
    let mut context = context(None, &[]);
    context.marked = vec![location.clone()];
    context.cursor = Some(location);
    let p = program(&["{marked}", "{name}", "x{path}"]);
    let invocation = expand(&p, &context).unwrap();
    assert_eq!(invocation.args[0].as_bytes(), &bytes[..]);
    assert_eq!(invocation.args[1].as_bytes(), b"caf\xe9 \xff.txt");
    assert_eq!(invocation.args[2].as_bytes(), [&b"x"[..], &bytes].concat());
}

#[test]
fn many_files_fit_or_are_refused_with_a_hint() {
    let paths: Vec<String> = (0..10_000)
        .map(|n| format!("/work/active/f{n:05}.txt"))
        .collect();
    let marked: Vec<&str> = paths.iter().map(String::as_str).collect();
    let p = program(&["{marked}"]);
    let context = context(None, &marked);
    let invocation = expand(&p, &context).unwrap();
    assert_eq!(invocation.args.len(), 10_000);
    // The same files do not fit a small command line: refused, naming the way out.
    let message = p
        .expand(
            &context,
            &BTreeMap::new(),
            "/bin/sh",
            ArgLimits {
                total: 100_000,
                single: 4096,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("10000 arguments") && message.contains("{marked_list}"),
        "{message}"
    );
    let long = format!("/work/active/{}", "n".repeat(300));
    let message = program(&["{path}"])
        .expand(
            &super::tests_context(&long),
            &BTreeMap::new(),
            "/bin/sh",
            ArgLimits {
                total: 100_000,
                single: 100,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(message.contains("more than the system allows"), "{message}");
}

#[test]
fn the_list_file_holds_the_marked_paths_and_goes_away() {
    let p = program(&["--from={marked_list}", "{marked_list}"]);
    let invocation = expand(
        &p,
        &context(
            None,
            &["/work/active/a b", "/work/active/c'd", "/work/active/ü"],
        ),
    )
    .unwrap();
    let list = invocation.list_file.as_ref().unwrap();
    let path = list.path().to_owned();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, "/work/active/a b\n/work/active/c'd\n/work/active/ü\n");
    // One file for both placeholders.
    assert_eq!(args(&invocation)[1], path.to_string_lossy());
    assert_eq!(args(&invocation)[0], format!("--from={}", path.display()));
    drop(invocation);
    assert!(!path.exists());
}

#[test]
fn a_name_with_a_line_break_cannot_go_into_the_list() {
    let message = expand(&program(&["{marked_list}"]), &context(None, &["/w/a\nb"]))
        .unwrap_err()
        .to_string();
    assert!(message.contains("line break"), "{message}");
}

#[cfg(unix)]
#[test]
fn the_list_file_keeps_the_bytes_of_names_that_are_not_unicode() {
    use std::os::unix::ffi::OsStringExt;
    let name = PathBuf::from(OsString::from_vec(b"/w/\xff\xfe".to_vec()));
    let mut context = context(None, &[]);
    context.marked = vec![Location::Local(name)];
    let invocation = expand(&program(&["{marked_list}"]), &context).unwrap();
    let bytes = std::fs::read(invocation.list_file.as_ref().unwrap().path()).unwrap();
    assert_eq!(bytes, b"/w/\xff\xfe\n");
}

#[test]
fn shell_mode_quotes_every_argument_for_the_shell() {
    let mut config = command(&["{name}", "{marked}", "-n", "{ask:Text}"]);
    config.shell = true;
    config.program = "tool --verbose".to_owned();
    let p = UserProgram::compile(&config).unwrap();
    let answers = BTreeMap::from([("Text".to_owned(), "it's $HOME".to_owned())]);
    let context = context(Some("/w/a b;c"), &["/w/x y", "/w/$(z)"]);
    let invocation = p
        .expand(&context, &answers, "/usr/bin/bash", ArgLimits::system())
        .unwrap();
    assert_eq!(invocation.program, "/usr/bin/bash");
    assert_eq!(invocation.args[0], "-c");
    assert_eq!(
        invocation.args[1],
        OsString::from(r"tool --verbose 'a b;c' '/w/x y' '/w/$(z)' '-n' 'it'\''s $HOME'")
    );
    assert_eq!(
        invocation.shell_line.as_deref(),
        Some(invocation.args[1].as_os_str())
    );
    let fish = p
        .expand(&context, &answers, "/usr/bin/fish", ArgLimits::system())
        .unwrap();
    assert_eq!(
        fish.args[1],
        OsString::from(r"tool --verbose 'a b;c' '/w/x y' '/w/$(z)' '-n' 'it\'s $HOME'")
    );
    let powershell = p
        .expand(&context, &answers, "pwsh", ArgLimits::system())
        .unwrap();
    assert_eq!(powershell.args[2], "-EncodedCommand");
}

#[test]
fn cmd_refuses_what_it_cannot_quote_and_quotes_the_rest() {
    let mut config = command(&["{name}"]);
    config.shell = true;
    let p = UserProgram::compile(&config).unwrap();
    let ok = p
        .expand(
            &context(Some("/w/a&b c"), &[]),
            &BTreeMap::new(),
            "cmd.exe",
            ArgLimits::system(),
        )
        .unwrap();
    assert_eq!(ok.raw_tail, Some(OsString::from("\"tool \"a&b c\"\"")));
    let refused = p
        .expand(
            &context(Some("/w/100%"), &[]),
            &BTreeMap::new(),
            "cmd.exe",
            ArgLimits::system(),
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("cannot take the character"), "{refused}");
}

#[cfg(unix)]
mod real_shell {
    use super::*;
    use std::process::Command;

    /// The quoting survives a real `sh`, `bash` and `dash`: every hostile name
    /// arrives as one argument and nothing runs.
    #[test]
    fn a_real_shell_receives_hostile_names_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let names = [
            "a b",
            "it's",
            "q\"d",
            "$(touch pwned)",
            "`touch pwned`",
            "x;touch pwned",
            "-n",
            "*",
            "~",
            "tab\tx",
            "new\nline",
            "back\\slash",
            "$HOME",
            "ü",
        ];
        let paths: Vec<String> = names.iter().map(|n| format!("/w/{n}")).collect();
        let marked: Vec<&str> = paths.iter().map(String::as_str).collect();
        let mut config = command(&["{marked_names}"]);
        // printf prints each argument followed by NUL.
        config.program = "printf '%s\\0'".to_owned();
        config.shell = true;
        let p = UserProgram::compile(&config).unwrap();
        for shell in [
            "/bin/sh",
            "/bin/bash",
            "/usr/bin/dash",
            "/usr/bin/zsh",
            "/usr/bin/fish",
        ] {
            if !Path::new(shell).exists() {
                continue;
            }
            let invocation = p
                .expand(
                    &context(None, &marked),
                    &BTreeMap::new(),
                    shell,
                    ArgLimits::system(),
                )
                .unwrap();
            let output = Command::new(&invocation.program)
                .args(&invocation.args)
                .current_dir(directory.path())
                .output()
                .unwrap();
            let got: Vec<&[u8]> = output.stdout.split(|b| *b == 0).collect();
            let want: Vec<&[u8]> = names.iter().map(|n| n.as_bytes()).collect();
            assert_eq!(got[..want.len()], want[..], "{shell}");
            assert!(!directory.path().join("pwned").exists(), "{shell}");
        }
    }

    /// Without the shell, a program started with the arguments sees them as given.
    #[test]
    fn a_program_receives_hostile_names_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let names = ["a b", "$(touch pwned)", "-n", "x;touch pwned", "new\nline"];
        let paths: Vec<String> = names.iter().map(|n| format!("/w/{n}")).collect();
        let marked: Vec<&str> = paths.iter().map(String::as_str).collect();
        let mut config = command(&["-c", "printf '%s\\0' \"$@\"", "sh", "{marked_names}"]);
        config.program = "sh".to_owned();
        let p = UserProgram::compile(&config).unwrap();
        let invocation = expand(&p, &context(None, &marked)).unwrap();
        let output = Command::new(&invocation.program)
            .args(&invocation.args)
            .current_dir(directory.path())
            .output()
            .unwrap();
        let got: Vec<&[u8]> = output.stdout.split(|b| *b == 0).collect();
        let want: Vec<&[u8]> = names.iter().map(|n| n.as_bytes()).collect();
        assert_eq!(got[..want.len()], want[..]);
        assert!(!directory.path().join("pwned").exists());
    }
}

#[cfg(windows)]
mod real_windows_shell {
    use super::*;
    use crate::platform::shells::windows_probe::{FILE_NAMES, probe, shells};
    use std::process::Command;

    fn names() -> Vec<&'static str> {
        // A backslash would be a folder separator in a file name.
        FILE_NAMES
            .iter()
            .copied()
            .filter(|n| !n.contains('\\'))
            .collect()
    }

    fn marked(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| format!("C:/w/{n}")).collect()
    }

    /// The whole path: placeholder expansion, quoting and a real shell.
    #[test]
    fn a_windows_shell_receives_marked_names_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let names = names();
        let paths = marked(&names);
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let mut config = command(&["{marked_names}"]);
        config.program = probe().to_string_lossy().into_owned();
        config.shell = true;
        let p = UserProgram::compile(&config).unwrap();
        for shell in shells() {
            let invocation = p
                .expand(
                    &context(None, &refs),
                    &BTreeMap::new(),
                    shell,
                    ArgLimits::system(),
                )
                .unwrap();
            // Run exactly what expand produced.
            let out = directory.path().join("argv.out");
            let _ = std::fs::remove_file(&out);
            let mut process = Command::new(&invocation.program);
            process.args(&invocation.args);
            {
                use std::os::windows::process::CommandExt as _;
                if let Some(tail) = &invocation.raw_tail {
                    process.raw_arg(tail);
                }
            }
            let output = process
                .current_dir(directory.path())
                .env("ARGV_OUT", &out)
                .output()
                .unwrap();
            let text = std::fs::read_to_string(&out)
                .unwrap_or_else(|_| panic!("{shell}: {}", String::from_utf8_lossy(&output.stderr)));
            let got: Vec<&str> = text.split_terminator('\0').collect();
            assert_eq!(got, names, "{shell}");
            assert!(!directory.path().join("pwned").exists(), "{shell}");
        }
    }

    /// cmd cannot quote a quote, a percent sign or a caret: the command is refused.
    #[test]
    fn cmd_refuses_names_it_cannot_quote() {
        let mut config = command(&["{marked_names}"]);
        config.program = probe().to_string_lossy().into_owned();
        config.shell = true;
        let p = UserProgram::compile(&config).unwrap();
        for name in ["50%", "%LCMD_PROBE_VAR%", "a^b", "q\"d"] {
            let paths = marked(&[name]);
            let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
            let result = p.expand(
                &context(None, &refs),
                &BTreeMap::new(),
                "cmd.exe",
                ArgLimits::system(),
            );
            assert!(result.is_err(), "{name:?}");
        }
    }

    /// Without a shell, `CreateProcess` receives each name as one argument.
    #[test]
    fn a_windows_program_receives_marked_names_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let names = names();
        let paths = marked(&names);
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let mut config = command(&["{marked_names}"]);
        config.program = probe().to_string_lossy().into_owned();
        let p = UserProgram::compile(&config).unwrap();
        let invocation = expand(&p, &context(None, &refs)).unwrap();
        let out = directory.path().join("argv.out");
        Command::new(&invocation.program)
            .args(&invocation.args)
            .env("ARGV_OUT", &out)
            .status()
            .unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        let got: Vec<&str> = text.split_terminator('\0').collect();
        assert_eq!(got, names);
    }
}
