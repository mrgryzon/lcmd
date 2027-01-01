use std::ffi::OsString;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::script::{Expression, ScriptEngine, ScriptLimit, Template};
use crate::{Attrs, EntryKind, Listing, Properties};

fn file(folder: &str, name: &str, size: u64) -> Arc<Entry> {
    Arc::new(Entry {
        name: OsString::from(name),
        location: Location::local(format!("{folder}/{name}")),
        kind: EntryKind::File,
        size: Some(size),
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    })
}

fn panel(
    folder: &str,
    files: &[(&str, u64)],
    marked: &[&str],
    cursor: Option<&str>,
) -> ScriptPanel {
    let files: Vec<Arc<Entry>> = files
        .iter()
        .map(|(name, size)| file(folder, name, *size))
        .collect();
    ScriptPanel {
        folder: Some(Location::local(folder)),
        cursor: cursor.and_then(|name| files.iter().find(|f| f.name == name).cloned()),
        marked: files
            .iter()
            .filter(|f| marked.iter().any(|name| f.name == *name))
            .cloned()
            .collect(),
        files,
    }
}

fn context() -> ScriptContext {
    ScriptContext {
        active_side: Side::Left,
        active: panel(
            "/work/left",
            &[("small.txt", 10), ("big.bin", 5000), ("huge.iso", 90_000)],
            &["small.txt"],
            Some("big.bin"),
        ),
        other: panel("/work/right", &[("other.txt", 1)], &[], Some("other.txt")),
        administrator: false,
    }
}

/// A host that records effects and answers questions from a list.
#[derive(Default)]
struct Recorder {
    effects: Mutex<Vec<ScriptEffect>>,
    questions: Mutex<Vec<Question>>,
    answers: Mutex<Vec<Option<Answer>>>,
}

impl Recorder {
    fn answering(answers: Vec<Option<Answer>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            ..Self::default()
        })
    }

    fn effects(&self) -> Vec<ScriptEffect> {
        self.effects.lock().unwrap().clone()
    }

    fn questions(&self) -> Vec<Question> {
        self.questions.lock().unwrap().clone()
    }
}

impl ScriptHost for Recorder {
    fn effect(&self, effect: ScriptEffect) {
        self.effects.lock().unwrap().push(effect);
    }

    fn ask(&self, question: Question, _: &CancelToken) -> Option<Answer> {
        self.questions.lock().unwrap().push(question);
        let mut answers = self.answers.lock().unwrap();
        if answers.is_empty() {
            None
        } else {
            answers.remove(0)
        }
    }
}

fn run_with(
    source: &str,
    host: &Arc<Recorder>,
    options: RunOptions,
    context: ScriptContext,
) -> Result<(), ScriptError> {
    UserScript::compile(source)?.run(
        context,
        Arc::clone(host) as Arc<dyn ScriptHost>,
        options,
        CancelToken::default(),
    )
}

fn run(source: &str) -> (Result<(), ScriptError>, Vec<ScriptEffect>) {
    let host = Arc::new(Recorder::default());
    let result = run_with(source, &host, RunOptions::default(), context());
    (result, host.effects())
}

fn effects(source: &str) -> Vec<ScriptEffect> {
    let (result, effects) = run(source);
    result.unwrap_or_else(|error| panic!("{source}: {error}"));
    effects
}

fn names(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

#[test]
fn the_context_is_bound() {
    let host = Recorder::answering(Vec::new());
    run_with(
        r#"
        message(cursor.name + " " + cursor.size + " " + cursor.path);
        message(marked.len() + " " + selection.len() + " " + files.len());
        message(folder + " | " + other_folder + " | " + other_cursor.name + " | " + side);
        message(other_marked.len() + " " + other_files.len() + " " + cursor.is_dir + cursor.ext);
        "#,
        &host,
        RunOptions::default(),
        context(),
    )
    .unwrap();
    assert_eq!(
        host.effects(),
        [
            ScriptEffect::Message("big.bin 5000 /work/left/big.bin".into()),
            ScriptEffect::Message("1 1 3".into()),
            ScriptEffect::Message("/work/left | /work/right | other.txt | left".into()),
            ScriptEffect::Message("0 1 falsebin".into()),
        ]
    );
    // Without marks the selection is the file under the cursor.
    let mut unmarked = context();
    unmarked.active.marked.clear();
    let host = Recorder::answering(Vec::new());
    run_with(
        "message(selection[0].name); message(type_of(other_marked))",
        &host,
        RunOptions::default(),
        unmarked,
    )
    .unwrap();
    assert_eq!(
        host.effects(),
        [
            ScriptEffect::Message("big.bin".into()),
            ScriptEffect::Message("array".into())
        ]
    );
}

#[test]
fn each_function_queues_its_effect() {
    let left = Side::Left;
    let local = Location::local;
    let table: &[(&str, ScriptEffect)] = &[
        (
            r#"navigate("/tmp")"#,
            ScriptEffect::Navigate {
                side: left,
                location: local("/tmp"),
            },
        ),
        (
            r#"navigate("other", "sub")"#,
            ScriptEffect::Navigate {
                side: Side::Right,
                location: local("/work/left/sub"),
            },
        ),
        (
            r#"navigate("right", other_folder)"#,
            ScriptEffect::Navigate {
                side: Side::Right,
                location: local("/work/right"),
            },
        ),
        (
            r#"open_tab("sftp://host/dir")"#,
            ScriptEffect::OpenTab {
                side: left,
                location: Location::Remote {
                    uri: "sftp://host/dir".into(),
                },
            },
        ),
        (
            r#"open_tab("left", "/srv")"#,
            ScriptEffect::OpenTab {
                side: left,
                location: local("/srv"),
            },
        ),
        (
            "mark(files.filter(|f| f.size > 1000))",
            ScriptEffect::Mark {
                side: left,
                names: names(&["big.bin", "huge.iso"]),
                change: MarkChange::Add,
            },
        ),
        (
            r#"unmark(["small.txt", cursor])"#,
            ScriptEffect::Mark {
                side: left,
                names: names(&["small.txt", "big.bin"]),
                change: MarkChange::Remove,
            },
        ),
        (
            "set_marks(cursor)",
            ScriptEffect::Mark {
                side: left,
                names: names(&["big.bin"]),
                change: MarkChange::Replace,
            },
        ),
        (
            "clear_marks()",
            ScriptEffect::Mark {
                side: left,
                names: Vec::new(),
                change: MarkChange::Replace,
            },
        ),
        (
            "set_clipboard(cursor.path)",
            ScriptEffect::Clipboard("/work/left/big.bin".into()),
        ),
        ("message(42)", ScriptEffect::Message("42".into())),
        (
            "copy_files(selection, other_folder)",
            ScriptEffect::Transfer {
                side: Some(Side::Right),
                sources: vec![local("/work/left/small.txt")],
                destination: local("/work/right"),
                moving: false,
            },
        ),
        (
            r#"move_files(["/abs/x", "rel"], "/backup")"#,
            ScriptEffect::Transfer {
                side: None,
                sources: vec![local("/abs/x"), local("/work/left/rel")],
                destination: local("/backup"),
                moving: true,
            },
        ),
        (
            "delete_files(files.filter(|f| f.size > 50000))",
            ScriptEffect::Delete {
                side: left,
                entries: vec![file("/work/left", "huge.iso", 90_000)],
                permanent: false,
            },
        ),
        (
            r#"delete_permanently("small.txt")"#,
            ScriptEffect::Delete {
                side: left,
                entries: vec![file("/work/left", "small.txt", 10)],
                permanent: true,
            },
        ),
        (
            "delete_files(other_files)",
            ScriptEffect::Delete {
                side: Side::Right,
                entries: vec![file("/work/right", "other.txt", 1)],
                permanent: false,
            },
        ),
        (
            r#"run_command("user.tidy")"#,
            ScriptEffect::RunCommand("user.tidy".into()),
        ),
        ("refresh()", ScriptEffect::Refresh),
    ];
    for (source, expected) in table {
        assert_eq!(effects(source), std::slice::from_ref(expected), "{source}");
    }
    // `exit()` ends a script early without an error.
    assert_eq!(
        effects("refresh(); exit(); refresh();"),
        [ScriptEffect::Refresh]
    );
    // Nothing to copy or delete: no job.
    assert_eq!(
        effects("copy_files([], other_folder); delete_files([])"),
        []
    );
}

#[test]
fn bad_arguments_name_the_line() {
    let cases = [
        ("message(1);\nnavigate(\"middle\", \"/x\")", "Unknown panel"),
        (
            "\n\ndelete_files(\"/elsewhere/file\")",
            "not shown in a panel",
        ),
        ("mark(5)", "Expected files"),
        ("delete_files([cursor, other_cursor])", "same panel"),
        ("run(\"x\", [[1]])", "must be a string"),
        ("run(\"x\", [], #{ colour: 1 })", "Unknown option"),
    ];
    for (source, text) in cases {
        let (result, _) = run(source);
        let Err(ScriptError::Runtime { message, position }) = &result else {
            panic!("{source}: {result:?}");
        };
        assert!(message.contains(text), "{source}: {message}");
        let line = source.lines().count();
        assert_eq!(position.map(|p| p.line), Some(line), "{source}");
    }
    // An error inside a function the script defines points into it, and the
    // message says where.
    let (result, _) = run("fn inner() {\n  nosuch();\n}\ninner();");
    let error = result.unwrap_err();
    assert!(error.to_string().contains("line 4"), "{error}");
    let (result, _) = run("let a = 1;\nlet b = a +;\n");
    let error = result.unwrap_err();
    assert!(matches!(error, ScriptError::Syntax { .. }), "{error:?}");
    assert_eq!(error.position().map(|p| p.line), Some(2));
}

#[test]
fn panel_effects_become_messages() {
    let mut state = AppState::new(
        Location::local("/work/left"),
        Location::local("/work/right"),
    );
    state.panel_mut(Side::Left).active_tab_mut().listing = Arc::new(Listing {
        location: Location::local("/work/left"),
        entries: ["a", "b", "c"]
            .iter()
            .map(|name| file("/work/left", name, 1))
            .collect(),
        generation: 0,
        complete: true,
    });
    let key = |name: &str| file("/work/left", name, 1).key();
    state
        .panel_mut(Side::Left)
        .active_tab_mut()
        .marks
        .set(key("a"), true);
    let marks = |change: MarkChange, list: &[&str]| {
        ScriptEffect::Mark {
            side: Side::Left,
            names: names(list),
            change,
        }
        .to_msgs(&state)
    };
    let keys_of = |msgs: Vec<Msg>| match msgs.as_slice() {
        [
            Msg::SetMarks {
                side: Side::Left,
                keys,
            },
        ] => keys
            .iter()
            .map(|key| key.name.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(keys_of(marks(MarkChange::Add, &["c", "zz"])), ["a", "c"]);
    assert_eq!(
        keys_of(marks(MarkChange::Remove, &["a"])),
        Vec::<String>::new()
    );
    assert_eq!(keys_of(marks(MarkChange::Replace, &["b"])), ["b"]);

    let navigate = ScriptEffect::Navigate {
        side: Side::Right,
        location: Location::local("/x"),
    }
    .to_msgs(&state);
    assert!(matches!(
        navigate.as_slice(),
        [
            Msg::SwitchActiveTo(Side::Right),
            Msg::Navigate(Location::Local(_)),
            Msg::SwitchActiveTo(Side::Left)
        ]
    ));
    let tab = ScriptEffect::OpenTab {
        side: Side::Left,
        location: Location::local("/y"),
    }
    .to_msgs(&state);
    assert!(matches!(tab.as_slice(), [Msg::OpenTabAt(_)]));
    let refresh = ScriptEffect::Refresh.to_msgs(&state);
    assert_eq!(
        refresh
            .iter()
            .filter(|msg| matches!(msg, Msg::Refresh))
            .count(),
        2
    );
    assert!(matches!(
        refresh.last(),
        Some(Msg::SwitchActiveTo(Side::Left))
    ));
    for app_effect in [
        ScriptEffect::Message("x".into()),
        ScriptEffect::Clipboard("x".into()),
        ScriptEffect::RunCommand("x".into()),
    ] {
        assert!(app_effect.to_msgs(&state).is_empty());
    }

    // The context of a script reads the same state.
    state.panel_mut(Side::Left).active_tab_mut().cursor = Some(key("b"));
    let context = ScriptContext::from_state(&state);
    assert_eq!(context.active.files.len(), 3);
    assert_eq!(context.active.marked.len(), 1);
    assert_eq!(context.active.cursor.as_ref().unwrap().name, "b");
    assert_eq!(context.other.folder, Some(Location::local("/work/right")));
}

#[test]
fn questions_wait_for_the_answers() {
    let host = Recorder::answering(vec![
        Some(Answer::Text("typed".into())),
        None,
        Some(Answer::Choice(1)),
        None,
        Some(Answer::Yes),
        Some(Answer::No),
    ]);
    run_with(
        r#"
        message(ask("Name?", "first"));
        message(type_of(ask("Again?")));
        message(choose("Pick", ["a", "b", 3]));
        message(type_of(choose("Pick again", ["x"])));
        message(confirm("Sure?"));
        message(confirm("Really?"));
        "#,
        &host,
        RunOptions::default(),
        context(),
    )
    .unwrap();
    assert_eq!(
        host.effects(),
        ["typed", "()", "b", "()", "true", "false"].map(|text| ScriptEffect::Message(text.into()))
    );
    assert_eq!(
        host.questions()[..3],
        [
            Question::Text {
                prompt: "Name?".into(),
                default: "first".into()
            },
            Question::Text {
                prompt: "Again?".into(),
                default: String::new()
            },
            Question::Choice {
                prompt: "Pick".into(),
                options: vec!["a".into(), "b".into(), "3".into()]
            },
        ]
    );
    let (result, _) = run("choose(\"x\", [])");
    assert!(result.is_err());
}

#[test]
fn the_functions_exist_only_on_the_user_command_engine() {
    let engine = ScriptEngine::new();
    let entry = file("/work", "a.txt", 1);
    let calls = [
        "navigate(\"/tmp\")",
        "open_tab(\"/tmp\")",
        "mark(\"a\")",
        "unmark(\"a\")",
        "set_marks(\"a\")",
        "clear_marks()",
        "set_clipboard(\"x\")",
        "message(\"x\")",
        "ask(\"x\")",
        "choose(\"x\", [\"a\"])",
        "confirm(\"x\")",
        "copy_files(\"a\", \"/tmp\")",
        "move_files(\"a\", \"/tmp\")",
        "delete_files(\"a\")",
        "delete_permanently(\"a\")",
        "run_command(\"x\")",
        "refresh()",
        "start(\"sh\", [])",
        "run(\"sh\", [])",
        "run_shell(\"sh\", [])",
    ];
    assert_eq!(calls.len(), registry::USER_FUNCTIONS.len());
    for call in calls {
        let name = call.split('(').next().unwrap();
        assert!(is_user_function(name), "{name}");
        // A column or filter expression.
        let expression = Expression::compile(&engine, call).unwrap();
        let error = expression.eval_text(&*entry).unwrap_err();
        assert!(
            error.to_string().contains("Function not found"),
            "{call}: {error}"
        );
        // A custom column template.
        let template = Template::compile(&engine, &format!("{{{call}}}")).unwrap();
        let error = template.render(&*entry).unwrap_err();
        assert!(
            error.to_string().contains("Function not found"),
            "{call}: {error}"
        );
        // The user command engine has it.
        assert!(UserScript::compile(call).is_ok(), "{call}");
    }
    // The user command variables do not exist elsewhere either.
    for variable in VARIABLES {
        assert!(
            Expression::compile(&engine, variable).is_err(),
            "{variable}"
        );
    }
}

#[test]
fn a_rename_mask_and_script_cannot_reach_the_functions() {
    let engine = ScriptEngine::new();
    let items = [(*file("/nonexistent-lcmd", "a.txt", 1)).clone()];
    let mask = crate::rename::RenameSpec {
        mask: "[=navigate(\"/tmp\")][N]".into(),
        ..crate::rename::RenameSpec::default()
    };
    let script = crate::rename::RenamePipeline {
        steps: vec![crate::rename::RenameSpec::default()],
        script: Some("run(\"sh\", []); name".to_owned()),
    };
    for pipeline in [crate::rename::RenamePipeline::single(mask), script] {
        let plan = crate::rename::RenamePlan::build_pipeline(&items, &pipeline, &engine);
        let error = plan.items[0].error.clone().unwrap_or_default();
        assert!(error.contains("Function not found"), "{error}");
    }
}

#[test]
fn scripts_have_no_file_process_or_eval_access() {
    // No modules, no `eval`, no file or process functions of Rhai.
    for source in ["import \"x\" as y;", "eval(\"1\")"] {
        let (result, _) = run(source);
        assert!(result.is_err(), "{source}");
    }
    for call in [
        "open_file(\"/etc/passwd\")",
        "read_file(\"/etc/passwd\")",
        "write_file(\"/tmp/x\", \"y\")",
        "File(\"/etc/passwd\")",
        "system(\"id\")",
        "exec(\"id\")",
        "spawn(\"id\")",
        "env(\"HOME\")",
        "timestamp()",
    ] {
        // Unknown, or a reserved word (`spawn`): never something that runs.
        let (result, effects) = run(call);
        let error = result.unwrap_err();
        assert!(
            error.to_string().contains("Function not found")
                || matches!(error, ScriptError::Syntax { .. }),
            "{call}: {error}"
        );
        assert_eq!(effects, []);
    }
    // Rhai's `sleep` blocks without counting operations: it is replaced.
    for call in ["sleep(100)", "sleep(100.0)"] {
        let started = Instant::now();
        let (result, _) = run(call);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("sleep is not available"), "{call}: {error}");
        assert!(started.elapsed() < Duration::from_secs(5), "{call}");
    }
}

#[test]
fn the_limits_stop_a_script() {
    let limit = |source: &str, options: RunOptions| {
        let host = Arc::new(Recorder::default());
        match run_with(source, &host, options, context()) {
            Err(ScriptError::Limit { limit, .. }) => limit,
            other => panic!("{source}: {other:?}"),
        }
    };
    let small = RunOptions {
        limits: ScriptLimits {
            max_operations: 10_000,
            ..ScriptLimits::user_command()
        },
        ..RunOptions::default()
    };
    assert_eq!(limit("loop {}", small.clone()), ScriptLimit::Operations);
    assert_eq!(
        limit("fn f(n) { f(n + 1) } f(0)", RunOptions::default()),
        ScriptLimit::CallLevels
    );
    assert_eq!(
        limit("let s = \"x\"; loop { s += s; }", RunOptions::default()),
        ScriptLimit::StringSize
    );
    // (Rhai measures an array on every push: a small limit keeps the test fast.)
    let arrays = RunOptions {
        limits: ScriptLimits {
            max_array_size: 1_000,
            ..ScriptLimits::user_command()
        },
        ..RunOptions::default()
    };
    assert_eq!(
        limit("let a = []; loop { a.push(1); }", arrays),
        ScriptLimit::ArraySize
    );
    // The wall clock: a long loop under a generous operation limit.
    let quick = RunOptions {
        limits: ScriptLimits {
            max_operations: 0,
            ..ScriptLimits::user_command()
        },
        time_limit: Duration::from_millis(200),
        ..RunOptions::default()
    };
    let started = Instant::now();
    assert_eq!(limit("loop {}", quick), ScriptLimit::Time);
    assert!(started.elapsed() < Duration::from_secs(10));
    // The higher limits of user command scripts are set explicitly.
    assert!(
        ScriptLimits::user_command().max_operations >= 10 * ScriptLimits::default().max_operations
    );
    assert!(ScriptLimits::user_command().max_string_size > OUTPUT_LIMIT);
    // A flood of effects.
    let (result, effects) = run("loop { refresh(); }");
    assert!(result.unwrap_err().to_string().contains("more than"));
    assert_eq!(effects.len(), functions::MAX_EFFECTS);
}

#[test]
fn time_spent_waiting_for_the_user_does_not_count() {
    struct Slow;
    impl ScriptHost for Slow {
        fn effect(&self, _: ScriptEffect) {}
        fn ask(&self, _: Question, _: &CancelToken) -> Option<Answer> {
            std::thread::sleep(Duration::from_millis(400));
            Some(Answer::Yes)
        }
    }
    let options = RunOptions {
        time_limit: Duration::from_millis(300),
        ..RunOptions::default()
    };
    let result = UserScript::compile("confirm(\"a\"); confirm(\"b\");")
        .unwrap()
        .run(context(), Arc::new(Slow), options, CancelToken::default());
    assert_eq!(result, Ok(()));
}

#[test]
fn cancel_stops_a_running_script_and_a_question() {
    struct Cancelling(CancelToken);
    impl ScriptHost for Cancelling {
        fn effect(&self, _: ScriptEffect) {
            panic!("no effect after Cancel");
        }
        fn ask(&self, _: Question, _: &CancelToken) -> Option<Answer> {
            self.0.cancel();
            Some(Answer::Yes)
        }
    }
    let cancel = CancelToken::default();
    let host = Arc::new(Recorder::default());
    let script = UserScript::compile("let n = 0; loop { n += 1; }").unwrap();
    let thread = {
        let cancel = cancel.clone();
        let host = Arc::clone(&host) as Arc<dyn ScriptHost>;
        std::thread::spawn(move || {
            let options = RunOptions {
                limits: ScriptLimits {
                    max_operations: 0,
                    ..ScriptLimits::user_command()
                },
                time_limit: Duration::from_secs(600),
                ..RunOptions::default()
            };
            script.run(context(), host, options, cancel)
        })
    };
    std::thread::sleep(Duration::from_millis(200));
    cancel.cancel();
    assert_eq!(thread.join().unwrap(), Err(ScriptError::Cancelled));

    // A question that is answered after Cancel does not go on.
    let cancel = CancelToken::default();
    let result = UserScript::compile("confirm(\"x\"); refresh();")
        .unwrap()
        .run(
            context(),
            Arc::new(Cancelling(cancel.clone())),
            RunOptions::default(),
            cancel,
        );
    assert_eq!(result, Err(ScriptError::Cancelled));
    assert!(ScriptError::Cancelled.position().is_none());
}

#[test]
fn programs_need_a_local_working_folder() {
    let mut remote = context();
    remote.active.folder = Some(Location::Remote {
        uri: "sftp://host/dir".into(),
    });
    let host = Arc::new(Recorder::default());
    let error = run_with("run(\"true\", [])", &host, RunOptions::default(), remote)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a local folder"), "{error}");
    // Entries of a remote panel are not program arguments.
    let mut remote_file = context();
    remote_file.active.cursor = Some(Arc::new(Entry {
        location: Location::Remote {
            uri: "sftp://host/x".into(),
        },
        ..(*file("/x", "x", 1)).clone()
    }));
    let error = run_with(
        "run(\"true\", [cursor])",
        &host,
        RunOptions::default(),
        remote_file,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("not a local folder"), "{error}");
}

#[cfg(unix)]
mod programs {
    use super::*;

    /// A context whose active folder is `directory`.
    fn in_folder(directory: &std::path::Path) -> ScriptContext {
        let mut context = context();
        context.active.folder = Some(Location::local(directory));
        context
    }

    fn output(source: &str, directory: &std::path::Path, options: RunOptions) -> Vec<String> {
        let host = Arc::new(Recorder::default());
        run_with(source, &host, options, in_folder(directory))
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        host.effects()
            .into_iter()
            .map(|effect| match effect {
                ScriptEffect::Message(text) => text,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_console_program_gets_its_input_and_returns_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let shown = output(
            r#"
            let r = run("sh", ["-c", "tr a-z A-Z; echo oops >&2; exit 3"], #{ input: "hello\n" });
            message(r.stdout);
            message(r.stderr);
            message(`${r.code} ${r.ok} ${r.truncated} ${r.timed_out}`);
            let p = run("pwd", []).stdout;
            p.trim();
            message(p);
            "#,
            dir.path(),
            RunOptions::default(),
        );
        assert_eq!(shown[0], "HELLO\n");
        assert_eq!(shown[1], "oops\n");
        assert_eq!(shown[2], "3 false false false");
        assert_eq!(
            std::fs::canonicalize(&shown[3]).unwrap(),
            std::fs::canonicalize(dir.path()).unwrap()
        );
    }

    #[test]
    fn hostile_names_arrive_intact_and_nothing_is_executed() {
        let dir = tempfile::tempdir().unwrap();
        let hostile = [
            "$(touch pwned)",
            "`touch pwned`",
            "; touch pwned",
            "a b\nc",
            "-rf",
            "' \" \\",
            "| touch pwned &",
        ];
        let list = hostile
            .iter()
            .map(|name| format!("{name:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        for function in ["run", "run_shell"] {
            let source = format!(
                r#"let r = {function}("printf", ["%s\n--\n", {list}]); message(r.stdout);"#
            );
            let shown = output(&source, dir.path(), RunOptions::default());
            let expected: String = hostile.iter().flat_map(|name| [*name, "\n--\n"]).collect();
            assert_eq!(shown[0], expected, "{function}");
            assert!(!dir.path().join("pwned").exists(), "{function}");
        }
        // An entry with such a name is passed as its exact path.
        let mut context = in_folder(dir.path());
        let name = "$(touch pwned) x";
        context.active.cursor = Some(file(&dir.path().to_string_lossy(), name, 1));
        let host = Arc::new(Recorder::default());
        run_with(
            "message(run(\"printf\", [\"%s\", cursor]).stdout)",
            &host,
            RunOptions::default(),
            context,
        )
        .unwrap();
        assert_eq!(
            host.effects(),
            [ScriptEffect::Message(format!(
                "{}/{name}",
                dir.path().display()
            ))]
        );
        assert!(!dir.path().join("pwned").exists());
    }

    #[test]
    fn output_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            output_limit: 1000,
            ..RunOptions::default()
        };
        let shown = output(
            r#"
            let r = run("sh", ["-c", "head -c 100000 /dev/zero | tr '\\0' x; head -c 5000 /dev/zero | tr '\\0' y >&2"]);
            message(`${r.stdout.len()} ${r.stderr.len()} ${r.truncated} ${r.code}`);
            "#,
            dir.path(),
            options,
        );
        assert_eq!(shown, ["1000 1000 true 0"]);
    }

    /// Whether a process is gone (or a zombie nobody reaped yet).
    fn gone(pid: i32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z')),
            Err(_) => nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err(),
        }
    }

    fn wait_gone(pid: i32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if gone(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn grandchild(dir: &std::path::Path) -> i32 {
        let path = dir.join("pid");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "no grandchild");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    const SPAWNS_A_GRANDCHILD: &str =
        r#"["-c", "sleep 60 & echo $! > pid.tmp && mv pid.tmp pid; wait"]"#;

    #[test]
    fn a_timeout_kills_the_program_and_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let shown = output(
            &format!(
                "let r = run(\"sh\", {SPAWNS_A_GRANDCHILD}, #{{ timeout: 1 }}); message(`${{r.timed_out}} ${{r.code}} ${{r.ok}}`);"
            ),
            dir.path(),
            RunOptions::default(),
        );
        // `()` shows as nothing.
        assert_eq!(shown, ["true  false"]);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(wait_gone(grandchild(dir.path())), "the grandchild survived");
    }

    #[test]
    fn cancel_kills_the_program_and_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancelToken::default();
        let script = UserScript::compile(&format!(
            "run(\"sh\", {SPAWNS_A_GRANDCHILD}); message(\"after\");"
        ))
        .unwrap();
        let host = Arc::new(Recorder::default());
        let thread = {
            let cancel = cancel.clone();
            let host = Arc::clone(&host) as Arc<dyn ScriptHost>;
            let context = in_folder(dir.path());
            std::thread::spawn(move || script.run(context, host, RunOptions::default(), cancel))
        };
        let pid = grandchild(dir.path());
        cancel.cancel();
        assert_eq!(thread.join().unwrap(), Err(ScriptError::Cancelled));
        assert_eq!(host.effects(), []);
        assert!(wait_gone(pid), "the grandchild survived");
    }

    #[test]
    fn programs_run_as_the_user_also_in_administrator_mode() {
        let dir = tempfile::tempdir().unwrap();
        let mut context = in_folder(dir.path());
        context.administrator = true;
        let host = Arc::new(Recorder::default());
        run_with(
            "let id = run(\"id\", [\"-u\"]).stdout; id.trim(); message(id)",
            &host,
            RunOptions::default(),
            context,
        )
        .unwrap();
        assert_eq!(
            host.effects(),
            [ScriptEffect::Message(nix::unistd::getuid().to_string())]
        );
    }

    #[test]
    fn ask_first_shows_the_program_and_a_no_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            confirm_programs: true,
            ..RunOptions::default()
        };
        let host = Recorder::answering(vec![Some(Answer::No)]);
        let result = run_with(
            "run(\"touch\", [\"made by script\"]); message(\"after\");",
            &host,
            options.clone(),
            in_folder(dir.path()),
        );
        assert_eq!(result, Err(ScriptError::Cancelled));
        assert!(!dir.path().join("made by script").exists());
        assert_eq!(
            host.questions(),
            [Question::RunProgram {
                line: "touch \"made by script\"".into()
            }]
        );
        let host = Recorder::answering(vec![Some(Answer::Yes), Some(Answer::Yes)]);
        run_with(
            "run(\"touch\", [\"made by script\"]); start(\"true\", []);",
            &host,
            options,
            in_folder(dir.path()),
        )
        .unwrap();
        assert!(dir.path().join("made by script").exists());
        assert_eq!(host.questions().len(), 2);
    }

    fn asking_first() -> RunOptions {
        RunOptions {
            confirm_programs: true,
            program_timeout: Duration::from_secs(60),
            ..RunOptions::default()
        }
    }

    fn asked(lines: &[&str]) -> Vec<Question> {
        lines
            .iter()
            .map(|line| Question::RunProgram {
                line: (*line).to_owned(),
            })
            .collect()
    }

    #[test]
    fn a_program_allowed_once_leaves_the_next_one_to_be_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let host = Recorder::answering(vec![Some(Answer::Yes), Some(Answer::No)]);
        let result = run_with(
            "run(\"touch\", [\"one\"]); run(\"touch\", [\"two\"]);",
            &host,
            asking_first(),
            in_folder(dir.path()),
        );
        assert_eq!(result, Err(ScriptError::Cancelled));
        assert_eq!(host.questions(), asked(&["touch one", "touch two"]));
        assert!(dir.path().join("one").exists());
        assert!(!dir.path().join("two").exists());
    }

    #[test]
    fn programs_allowed_for_the_run_are_not_asked_about_again() {
        let dir = tempfile::tempdir().unwrap();
        // Only the first program is asked about; the question of the script
        // itself is still asked, and that answer does not say yes to it.
        let host = Recorder::answering(vec![Some(Answer::YesForRun), Some(Answer::YesForRun)]);
        run_with(
            "run(\"touch\", [\"one\"]);\n\
             run(\"mkdir\", [\"-p\", \"other arguments\"]);\n\
             run_shell(\"touch\", [\"three\"]);\n\
             start(\"true\", []);\n\
             if confirm(\"Go on?\") { run(\"touch\", [\"confirmed\"]); }",
            &host,
            asking_first(),
            in_folder(dir.path()),
        )
        .unwrap();
        let mut questions = asked(&["touch one"]);
        questions.push(Question::YesNo {
            question: "Go on?".into(),
        });
        assert_eq!(host.questions(), questions);
        assert!(dir.path().join("one").exists());
        assert!(dir.path().join("other arguments").is_dir());
        assert!(dir.path().join("three").exists());
        assert!(!dir.path().join("confirmed").exists());
    }

    #[test]
    fn every_run_asks_again_however_the_one_before_ended() {
        let dir = tempfile::tempdir().unwrap();
        let script = UserScript::compile("run(\"touch\", [\"made\"]); throw \"stop\";").unwrap();
        for answer in [Answer::YesForRun, Answer::No] {
            let host = Recorder::answering(vec![Some(answer.clone())]);
            let result = script.run(
                in_folder(dir.path()),
                Arc::clone(&host) as Arc<dyn ScriptHost>,
                asking_first(),
                CancelToken::default(),
            );
            assert!(result.is_err());
            assert_eq!(host.questions(), asked(&["touch made"]), "{answer:?}");
            assert_eq!(
                dir.path().join("made").exists(),
                answer == Answer::YesForRun
            );
            let _ = std::fs::remove_file(dir.path().join("made"));
        }
    }

    #[test]
    fn a_script_cannot_catch_the_refusal_and_run_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let host = Recorder::answering(vec![Some(Answer::No), Some(Answer::YesForRun)]);
        let result = run_with(
            "try { run(\"touch\", [\"one\"]); } catch {} run(\"touch\", [\"two\"]);",
            &host,
            asking_first(),
            in_folder(dir.path()),
        );
        assert_eq!(result, Err(ScriptError::Cancelled));
        assert_eq!(host.questions(), asked(&["touch one"]));
        assert!(!dir.path().join("one").exists());
        assert!(!dir.path().join("two").exists());
    }

    #[test]
    fn two_runs_at_once_do_not_share_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        // Each script waits for a file of the other, so both are running when
        // the second one is asked about its later program.
        let wait = |file: &str| {
            format!("run(\"sh\", [\"-c\", \"while [ ! -e {file} ]; do sleep 0.02; done\"]);")
        };
        let first = format!(
            "run(\"touch\", [\"a1\"]); {} run(\"touch\", [\"a2\"]);",
            wait("b1")
        );
        let second = format!(
            "{} run(\"touch\", [\"b1\"]); run(\"touch\", [\"b2\"]);",
            wait("a1")
        );
        let allowing = Recorder::answering(vec![Some(Answer::YesForRun)]);
        let once =
            Recorder::answering(vec![Some(Answer::Yes), Some(Answer::Yes), Some(Answer::No)]);
        std::thread::scope(|scope| {
            let runs = [(&first, &allowing), (&second, &once)].map(|(source, host)| {
                let context = in_folder(dir.path());
                scope.spawn(move || run_with(source, host, asking_first(), context))
            });
            let [first, second] = runs.map(|run| run.join().unwrap());
            assert_eq!(first, Ok(()));
            assert_eq!(second, Err(ScriptError::Cancelled));
        });
        assert_eq!(allowing.questions().len(), 1);
        assert_eq!(once.questions().len(), 3);
        assert!(dir.path().join("a2").exists());
        assert!(!dir.path().join("b2").exists());
    }

    #[test]
    fn start_returns_at_once_and_missing_programs_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        output(
            "start(\"sh\", [\"-c\", \"sleep 2; touch started\"]); message(\"back\");",
            dir.path(),
            RunOptions::default(),
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        let host = Arc::new(Recorder::default());
        let error = run_with(
            "run(\"lcmd-no-such-program\", [])",
            &host,
            RunOptions::default(),
            in_folder(dir.path()),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("lcmd-no-such-program was not found"),
            "{error}"
        );
        assert!(error.contains("line 1"), "{error}");
    }
}

/// PowerShell reports its progress as CLIXML on a captured stderr, so
/// `run_shell` turns it off in front of the line it builds.
#[cfg(unix)]
#[test]
fn run_shell_turns_powershells_progress_records_off() {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    // Stands in for PowerShell: shows its `-EncodedCommand` argument.
    let shell = dir.path().join("pwsh");
    std::fs::write(&shell, "#!/bin/sh\nprintf '%s' \"$4\"\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut context = context();
    context.active.folder = Some(Location::local(dir.path()));
    let host = Arc::new(Recorder::default());
    let options = RunOptions {
        shell: shell.to_string_lossy().into_owned(),
        ..RunOptions::default()
    };
    run_with(
        "message(run_shell(\"tool\", [\"a b\"]).stdout)",
        &host,
        options,
        context,
    )
    .unwrap();
    let [ScriptEffect::Message(encoded)] = &host.effects()[..] else {
        panic!("no output")
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap();
    let text: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    assert_eq!(
        String::from_utf16(&text).unwrap(),
        "$ProgressPreference = 'SilentlyContinue'; \
         & { $PSNativeCommandArgumentPassing = 'Legacy'; tool 'a b' }"
    );
}

/// The real Windows PowerShell leaves nothing of its own in `stderr`.
#[cfg(windows)]
#[test]
fn run_shell_with_windows_powershell_has_an_empty_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let mut context = context();
    context.active.folder = Some(Location::local(dir.path()));
    let host = Arc::new(Recorder::default());
    let options = RunOptions {
        shell: "powershell.exe".to_owned(),
        ..RunOptions::default()
    };
    run_with(
        "let r = run_shell(\"cmd.exe\", [\"/c\", \"echo hi\"]); \
         message(r.stdout); message(r.stderr)",
        &host,
        options,
        context,
    )
    .unwrap();
    let effects = host.effects();
    let [ScriptEffect::Message(stdout), ScriptEffect::Message(stderr)] = &effects[..] else {
        panic!("{effects:?}")
    };
    assert_eq!(stdout.trim(), "hi");
    assert_eq!(stderr, "");
}
