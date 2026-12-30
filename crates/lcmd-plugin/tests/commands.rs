//! Commands of plugins as jobs, with the plugin of `python/test_commands.py`
//! and the example of `docs/PLUGINS.md`.

#[allow(dead_code)]
mod support;

use std::sync::{Arc, mpsc};
use std::time::Instant;

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Outcome};
use lcmd_core::plugin_command::{
    self, CommandAnswer, CommandContext, PluginCommandRun, RememberedChoices,
};
use lcmd_core::plugins::{ChoiceQuestion, GivenPassword, PasswordQuestion, PluginHost, Questions};
use lcmd_core::secret::Password;
use lcmd_core::{CancelToken, Entry, Location};
use support::{Fixture, Folder, PATIENCE, folder};

/// Answers every question, and counts them.
#[derive(Default)]
struct Answers {
    asked: std::sync::Mutex<Vec<String>>,
    decline: bool,
}

impl Questions for Answers {
    fn password(&self, question: &PasswordQuestion, _: &CancelToken) -> Option<GivenPassword> {
        self.asked
            .lock()
            .unwrap()
            .push(format!("password {}", question.place));
        (!self.decline).then(|| GivenPassword::for_now(Password::new("secret")))
    }

    fn choose(&self, question: &ChoiceQuestion, _: &CancelToken) -> Option<String> {
        self.asked.lock().unwrap().push(question.title.clone());
        (!self.decline).then(|| "red".to_owned())
    }
}

struct Run {
    host: Arc<PluginHost>,
    files: Folder,
    /// Removed with the plugins at the end, after the host ended them.
    _plugins: Fixture,
}

const ID: &str = "test.commands";

impl Run {
    fn new(manifest: &str, program: (&str, &str)) -> Option<Self> {
        let plugins = Fixture::new();
        if !plugins.python() {
            return None;
        }
        let id = toml_id(manifest);
        plugins.write(
            &id,
            &[
                ("plugin.toml", manifest),
                program,
                (
                    "lcmd_plugin.py",
                    include_str!("../../../plugins/python/lcmd_plugin.py"),
                ),
            ],
        );
        let host = Arc::new(plugins.host());
        let files = folder();
        std::fs::write(files.path.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::create_dir(files.path.join("sub")).unwrap();
        Some(Self {
            _plugins: plugins,
            host,
            files,
        })
    }

    fn scripted() -> Option<Self> {
        Self::new(
            include_str!("python/commands.toml"),
            ("test_commands.py", include_str!("python/test_commands.py")),
        )
    }

    fn entry(&self, name: &str) -> Arc<Entry> {
        let location = Location::local(self.files.path.join(name));
        let registry = lcmd_core::vfs::VfsRegistry::default();
        Arc::new(registry.resolve(&location).stat(&location).unwrap())
    }

    fn job(
        &self,
        id: &str,
        command: &str,
        items: &[&str],
        questions: Arc<Answers>,
        remembered: &RememberedChoices,
    ) -> (
        PluginCommandRun,
        Arc<std::sync::Mutex<Option<CommandAnswer>>>,
    ) {
        let found = plugin_command::commands(&self.host, |_| true)
            .into_iter()
            .find(|found| found.plugin == id && found.spec.id == command)
            .expect("the command");
        let context = CommandContext {
            folder: Location::local(&self.files.path),
            items: items.iter().map(|name| self.entry(name)).collect(),
            other_folder: Location::local(self.files.path.join("sub")),
        };
        let run = PluginCommandRun::new(
            Arc::clone(&self.host),
            found,
            context,
            questions,
            Arc::clone(remembered),
        );
        let answer = run.answer();
        (run, answer)
    }

    /// Runs a command to its end; `cancel` after the first progress with a
    /// text.
    fn run(
        &self,
        command: &str,
        items: &[&str],
        questions: Arc<Answers>,
        cancel: bool,
    ) -> (Outcome, Option<CommandAnswer>) {
        let (run, answer) = self.job(ID, command, items, questions, &RememberedChoices::default());
        let (outcome, _) = finish(run, cancel);
        let answer = answer.lock().unwrap().take();
        (outcome, answer)
    }
}

fn toml_id(manifest: &str) -> String {
    manifest
        .lines()
        .find_map(|line| line.strip_prefix("id = "))
        .unwrap()
        .trim_matches('"')
        .to_owned()
}

/// The outcome of the job, and what it said about its progress.
fn finish(run: PluginCommandRun, cancel: bool) -> (Outcome, Vec<String>) {
    let manager = JobManager::new(1);
    let events: mpsc::Receiver<JobEvent> = manager.subscribe();
    let id = manager.submit(run);
    let begin = Instant::now();
    let mut notes = Vec::new();
    loop {
        let left = PATIENCE.saturating_sub(begin.elapsed());
        match events.recv_timeout(left).expect("the job ends") {
            JobEvent::Progress { progress, .. } => {
                if let Some(note) = progress.note {
                    notes.push(note);
                    if cancel {
                        manager.cancel(id);
                    }
                }
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return (outcome, notes),
            _ => {}
        }
    }
}

fn text(answer: Option<CommandAnswer>) -> String {
    answer.unwrap().text.unwrap()
}

#[test]
fn a_command_gets_what_is_marked_and_answers() {
    let Some(run) = Run::scripted() else {
        return;
    };
    let ask = Arc::new(Answers::default());
    let (outcome, answer) = run.run("echo", &["a.txt", "sub"], Arc::clone(&ask), false);
    assert_eq!(outcome, Outcome::Ok);
    let text = text(answer);
    let folder = run.files.path.display().to_string();
    assert!(text.contains(&format!("folder {folder}\n")), "{text}");
    assert!(text.contains("language en\n"), "{text}");
    assert!(text.contains("a.txt False "), "{text}");
    assert!(text.contains("one\ntwo"), "{text}");
    assert!(text.contains("sub True "), "{text}");

    let (_, answer) = run.run("message", &["a.txt"], Arc::clone(&ask), false);
    assert_eq!(answer.unwrap().message.as_deref(), Some("Done with 1"));

    let (_, answer) = run.run("make", &[], ask, false);
    let answer = answer.unwrap();
    assert_eq!(
        answer.open,
        Some(Location::local(run.files.path.join("made")))
    );
    assert_eq!(answer.select, ["wanted.txt"]);
}

#[test]
fn errors_name_the_plugin() {
    let Some(run) = Run::scripted() else {
        return;
    };
    for (command, says) in [
        ("fail", "The disk is on fire."),
        ("crash", "ended unexpectedly"),
        ("lie", "a path is not absolute"),
        ("long", "the message is too long"),
    ] {
        let (outcome, answer) = run.run(command, &[], Arc::default(), false);
        let Outcome::Failed(error) = outcome else {
            panic!("{command}: {outcome:?}");
        };
        assert!(error.contains("“Test commands”"), "{error}");
        assert!(error.contains(says), "{error}");
        assert_eq!(answer, None);
    }
}

#[test]
fn a_command_can_be_cancelled() {
    let Some(run) = Run::scripted() else {
        return;
    };
    let (job, _) = run.job(
        ID,
        "wait",
        &[],
        Arc::default(),
        &RememberedChoices::default(),
    );
    let (outcome, notes) = finish(job, true);
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(notes[0].starts_with("Waiting "), "{notes:?}");
}

#[test]
fn a_command_may_ask() {
    let Some(run) = Run::scripted() else {
        return;
    };
    let ask = Arc::new(Answers::default());
    let remembered = RememberedChoices::default();
    for _ in 0..2 {
        let (job, answer) = run.job(ID, "ask", &[], Arc::clone(&ask), &remembered);
        assert_eq!(finish(job, false).0, Outcome::Ok);
        let answer = answer.lock().unwrap().take().unwrap();
        assert_eq!(answer.message.as_deref(), Some("Chose red"));
    }
    // Remembered the second time.
    assert_eq!(*ask.asked.lock().unwrap(), ["Which colour?"]);
    let (_, answer) = run.run("password", &[], Arc::clone(&ask), false);
    assert_eq!(answer.unwrap().message.as_deref(), Some("Got secret"));
    assert_eq!(ask.asked.lock().unwrap()[1], "password Ask a password");
    let declines = Arc::new(Answers {
        decline: true,
        ..Answers::default()
    });
    assert_eq!(
        run.run("password", &[], declines, false).0,
        Outcome::Cancelled
    );
}

#[test]
fn a_plugin_that_is_stopped_fails_its_command() {
    let Some(run) = Run::scripted() else {
        return;
    };
    let (job, _) = run.job(
        ID,
        "wait",
        &[],
        Arc::default(),
        &RememberedChoices::default(),
    );
    let host = Arc::clone(&run.host);
    let stop = std::thread::spawn(move || {
        support::eventually("the command runs", || host.status(ID).running);
        std::thread::sleep(std::time::Duration::from_millis(300));
        host.stop(ID);
    });
    let (outcome, _) = finish(job, false);
    stop.join().unwrap();
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
}

#[test]
fn the_python_example_counts_lines() {
    let Some(run) = Run::new(
        include_str!("../../../plugins/examples/lines-python/plugin.toml"),
        (
            "lines.py",
            include_str!("../../../plugins/examples/lines-python/lines.py"),
        ),
    ) else {
        return;
    };
    let id = "org.example.lines";
    for (command, items, message, text) in [
        ("count", &["a.txt"][..], Some("Lines: 2"), None),
        (
            "markdown",
            &["a.txt", "sub"][..],
            None,
            Some("- a.txt\n- sub/\n"),
        ),
    ] {
        let (job, answer) = run.job(
            id,
            command,
            items,
            Arc::default(),
            &RememberedChoices::default(),
        );
        assert_eq!(finish(job, false).0, Outcome::Ok, "{command}");
        let answer = answer.lock().unwrap().take().unwrap();
        assert_eq!(answer.message.as_deref(), message);
        assert_eq!(answer.text.as_deref(), text);
    }
    run.host.shutdown();
}
