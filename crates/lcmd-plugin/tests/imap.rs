//! The IMAP sample plugin (`plugins/examples/imap-python`): its unit tests in Python,
//! and lcmd's side of it through the real plugin host, against a scripted server
//! (`python/fake_imap.py`) and, where it is installed, against Dovecot.

// Not every test file uses all of it.
#[allow(dead_code)]
mod support;

use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lcmd_core::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::ops::Delete;
use lcmd_core::plugin_command::{self, CommandContext, PluginCommandRun, RememberedChoices};
use lcmd_core::plugins::protocol::form::{FormReply, default_value};
use lcmd_core::plugins::{
    ChoiceQuestion, FormQuestion, GivenPassword, PasswordQuestion, PluginConnection,
    PluginFileSystemOptions, PluginFileSystems, PluginHost, PluginPlace, Questions,
};
use lcmd_core::vfs::VfsRegistry;
use lcmd_core::vfs::plugin::{SCHEME, needs_connect};
use lcmd_core::{BasicPlatform, CancelToken, Copy, Entry, Location, Move, Password, VfsError};
use serde_json::{Value, json};
use support::{Fixture, Folder, PATIENCE, folder};

const ID: &str = "org.example.imap";
/// Python for the tests that start it themselves. On Windows `python3` is a
/// program that opens the Microsoft Store.
const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };
/// As in `python/fake_imap.py`.
const USER: &str = "ann@example.org";
const PASSWORD: &str = "corr \"ect\" \\ horse ź";

macro_rules! plugin_file {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../../../plugins/examples/imap-python/", $name)),
        )
    };
}

const PLUGIN: [(&str, &str); 7] = [
    plugin_file!("plugin.toml"),
    plugin_file!("imap.py"),
    plugin_file!("mailbox_fs.py"),
    plugin_file!("imap_link.py"),
    plugin_file!("names.py"),
    plugin_file!("search.py"),
    (
        "lcmd_plugin.py",
        include_str!("../../../plugins/python/lcmd_plugin.py"),
    ),
];

const FAKE: &str = include_str!("python/fake_imap.py");

#[test]
fn the_unit_tests_of_the_plugin_pass() {
    if !Fixture::new().python() {
        return;
    }
    let tests = folder();
    for (name, text) in PLUGIN.into_iter().chain([
        ("fake_imap.py", FAKE),
        ("test_imap.py", include_str!("python/test_imap.py")),
    ]) {
        std::fs::write(tests.path.join(name), text).unwrap();
    }
    let output = Command::new(PYTHON)
        .args(["-B", "-m", "unittest", "-v", "test_imap"])
        .current_dir(&tests.path)
        .env_remove("SSL_CERT_FILE")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    println!("{said}");
}

/// A self-signed certificate for `localhost`; `None` without OpenSSL.
struct Certificate {
    folder: Folder,
}

impl Certificate {
    fn new() -> Option<Self> {
        let folder = folder();
        let made = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
            .args(["ec_paramgen_curve:prime256v1", "-nodes", "-days", "2"])
            .args(["-subj", "/CN=localhost"])
            .args(["-addext", "subjectAltName=DNS:localhost"])
            .args(["-keyout", "key.pem", "-out", "cert.pem"])
            .current_dir(&folder.path)
            .output();
        if !made.is_ok_and(|output| output.status.success()) {
            eprintln!("SKIPPED: openssl is not installed, the IMAP plugin was not tested");
            return None;
        }
        Some(Self { folder })
    }

    fn cert(&self) -> PathBuf {
        self.folder.path.join("cert.pem")
    }

    fn key(&self) -> PathBuf {
        self.folder.path.join("key.pem")
    }
}

/// The plugin installed and turned on, as lcmd sees it.
struct World {
    host: Arc<PluginHost>,
    systems: PluginFileSystems,
    registry: Arc<VfsRegistry>,
    connections: Mutex<Vec<PluginConnection>>,
    _plugins: Fixture,
}

impl World {
    /// With `trusted`, the plugin takes that certificate for the system's authorities
    /// (there is no setting of the plugin for it, on purpose).
    fn new(plugins: Fixture, trusted: Option<&Path>) -> Self {
        let installed = plugins.write(ID, &PLUGIN);
        if let Some(cert) = trusted {
            let wrapper = format!(
                "import os, runpy, sys\nos.environ['SSL_CERT_FILE'] = {:?}\n\
                 sys.argv[0] = 'imap.py'\nrunpy.run_path('imap.py', run_name='__main__')\n",
                cert.to_str().unwrap()
            );
            std::fs::write(installed.join("trusting.py"), wrapper).unwrap();
            let manifest = PLUGIN[0]
                .1
                .replace("file = \"imap.py\"", "file = \"trusting.py\"");
            std::fs::write(installed.join("plugin.toml"), manifest).unwrap();
        }
        let mut options = plugins.options();
        options.forms = true;
        let host = Arc::new(PluginHost::new(options));
        let systems = PluginFileSystems::new(Arc::clone(&host), PluginFileSystemOptions::default());
        assert!(
            systems.host().plugins().iter().all(|p| p.manifest.is_ok()),
            "{:?}",
            systems.host().plugins()
        );
        systems.set_enabled([ID.to_owned()]);
        let registry = VfsRegistry::default();
        registry.register_scheme(SCHEME, systems.vfs());
        Self {
            host,
            systems,
            registry: Arc::new(registry),
            connections: Mutex::default(),
            _plugins: plugins,
        }
    }

    fn connection(&self, id: &str, port: u16, security: &str, user: &str) -> Location {
        self.connection_with(id, port, security, user, false)
    }

    /// Saves a connection to `localhost`, beside those saved before; its root.
    fn connection_with(
        &self,
        id: &str,
        port: u16,
        security: &str,
        user: &str,
        show_deleted: bool,
    ) -> Location {
        let mut connections = self.connections.lock().unwrap();
        connections.retain(|saved| saved.id != id);
        connections.push(PluginConnection {
            id: id.into(),
            plugin: ID.into(),
            scheme: "imap".into(),
            settings: [
                ("host".to_owned(), json!("localhost")),
                ("port".to_owned(), json!(port)),
                ("security".to_owned(), json!(security)),
                ("user".to_owned(), json!(user)),
                ("show_deleted".to_owned(), json!(show_deleted)),
            ]
            .into(),
            ..PluginConnection::default()
        });
        self.systems.set_connections(connections.iter().cloned());
        Location::Remote {
            uri: PluginPlace::root(ID, "imap", Some(id)).to_uri(),
        }
    }

    fn connect(&self, root: &Location, passwords: &[&str]) -> (Result<(), VfsError>, Vec<bool>) {
        let user = Arc::new(User::typing(passwords));
        let result = self
            .systems
            .connect(root, Arc::clone(&user) as _, &CancelToken::default())
            .map(drop);
        let asked = user.asked.lock().unwrap().clone();
        (result, asked)
    }

    fn list(&self, location: &Location) -> Result<Vec<Entry>, VfsError> {
        let mut all = Vec::new();
        self.registry.resolve(location).read_dir(
            location,
            &CancelToken::default(),
            &mut |chunk| all.extend(chunk),
        )?;
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    fn names(&self, location: &Location) -> Vec<String> {
        let entries = self.list(location).unwrap();
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn read(&self, location: &Location) -> Vec<u8> {
        let mut contents = Vec::new();
        self.registry
            .resolve(location)
            .open_read(location)
            .unwrap()
            .read_to_end(&mut contents)
            .unwrap();
        contents
    }
}

impl World {
    /// Runs "Search on the server" in `folder`; the folder it opens.
    fn search(&self, folder: &Location, user: &Arc<User>) -> Option<Location> {
        let command = plugin_command::commands(&self.host, |_| true)
            .into_iter()
            .next()
            .expect("the command");
        let context = CommandContext {
            folder: folder.clone(),
            items: Vec::new(),
            other_folder: folder.clone(),
        };
        let run = PluginCommandRun::new(
            Arc::clone(&self.host),
            command,
            context,
            Arc::clone(user) as _,
            RememberedChoices::default(),
        )
        .with_places(self.systems.clone());
        let answer = run.answer();
        self.done(run);
        let answer = answer.lock().unwrap().take().unwrap();
        answer.open
    }

    /// The one entry of `folder` whose name starts with `start`.
    fn find(&self, folder: &Location, start: &str) -> Location {
        let names = self.names(folder);
        let found: Vec<_> = names.iter().filter(|n| n.starts_with(start)).collect();
        assert_eq!(found.len(), 1, "{start} in {names:?}");
        child(folder, found[0])
    }

    /// Starts a job; `cancel_when` cancels it once it holds. Its questions about
    /// existing files are answered with "Skip all", about errors with "Abort". The
    /// outcome and the messages of the errors asked about.
    fn job(
        &self,
        operation: impl Operation + 'static,
        cancel_when: Option<&dyn Fn() -> bool>,
    ) -> (Outcome, Vec<String>) {
        let manager =
            JobManager::with_services(1, Arc::clone(&self.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        let mut errors = Vec::new();
        let begin = Instant::now();
        let mut cancel_when = cancel_when;
        let mut last = String::new();
        loop {
            assert!(
                begin.elapsed() < PATIENCE,
                "the job does not end: {last} {errors:?}"
            );
            if cancel_when.is_some_and(|condition| condition()) {
                manager.cancel(id);
                cancel_when = None;
            }
            let Ok(event) = receiver.recv_timeout(Duration::from_millis(20)) else {
                continue;
            };
            last = format!("{event:?}");
            match event {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return (outcome, errors),
                JobEvent::Question {
                    question, reply, ..
                } => {
                    let answer = match &question {
                        JobQuestion::Conflict { .. } => Answer::ApplyToAll(Box::new(Answer::Skip)),
                        other => {
                            errors.push(format!("{other:?}"));
                            Answer::Abort
                        }
                    };
                    reply.send(answer).unwrap();
                }
                _ => {}
            }
        }
    }

    /// Runs a job that must succeed.
    fn done(&self, operation: impl Operation + 'static) {
        let (outcome, errors) = self.job(operation, None);
        assert!(matches!(outcome, Outcome::Ok), "{outcome:?} {errors:?}");
    }

    /// Runs a job that must fail with `text` in what it says.
    fn fails(&self, operation: impl Operation + 'static, text: &str) {
        let (outcome, errors) = self.job(operation, None);
        let said = format!("{outcome:?} {errors:?}");
        assert!(!matches!(outcome, Outcome::Ok), "{said}");
        assert!(said.contains(text), "{said}");
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.host.shutdown();
    }
}

/// Types passwords, answers questions and fills in forms, each in the given order;
/// declines when there is nothing left.
#[derive(Default)]
struct User {
    passwords: Mutex<Vec<String>>,
    /// Whether each question said that the last password was wrong.
    asked: Mutex<Vec<bool>>,
    choices: Mutex<Vec<&'static str>>,
    /// Each question, and how many passwords were asked for before it.
    questions: Mutex<Vec<(ChoiceQuestion, usize)>>,
    form: Option<Value>,
    forms: Mutex<Vec<FormQuestion>>,
}

impl User {
    fn typing(passwords: &[&str]) -> Self {
        Self {
            passwords: Mutex::new(passwords.iter().rev().map(|&p| p.to_owned()).collect()),
            ..Self::default()
        }
    }
}

impl Questions for User {
    fn password(&self, question: &PasswordQuestion, _: &CancelToken) -> Option<GivenPassword> {
        self.asked.lock().unwrap().push(question.wrong);
        self.passwords
            .lock()
            .unwrap()
            .pop()
            .map(|text| GivenPassword::for_now(Password::new(&text)))
    }

    fn choose(&self, question: &ChoiceQuestion, _: &CancelToken) -> Option<String> {
        let asked = self.asked.lock().unwrap().len();
        self.questions
            .lock()
            .unwrap()
            .push((question.clone(), asked));
        self.choices.lock().unwrap().pop().map(str::to_owned)
    }

    fn form(&self, question: &FormQuestion, _: &CancelToken) -> Option<FormReply> {
        self.forms.lock().unwrap().push(question.clone());
        let values = serde_json::from_value(self.form.clone()?).unwrap();
        Some(FormReply { values })
    }
}

fn child(folder: &Location, name: &str) -> Location {
    let place = PluginPlace::of(folder).unwrap().child(name);
    Location::Remote {
        uri: place.to_uri(),
    }
}

fn inside(container: &Location, name: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(PathBuf::from(name)),
    }
}

/// The scripted server as a program of its own.
struct Server {
    child: Child,
    port: u16,
    files: Folder,
}

impl Server {
    fn start(certificate: &Certificate, starttls: bool) -> Self {
        Self::start_with(certificate, starttls, &[])
    }

    fn start_with(certificate: &Certificate, starttls: bool, more: &[&str]) -> Self {
        let files = folder();
        std::fs::write(files.path.join("fake_imap.py"), FAKE).unwrap();
        let mut command = Command::new(PYTHON);
        command
            .arg("-B")
            .arg(files.path.join("fake_imap.py"))
            .arg("--cert")
            .arg(certificate.cert())
            .arg("--key")
            .arg(certificate.key())
            .arg("--log")
            .arg(files.path.join("log"))
            .args(more)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if starttls {
            command.arg("--starttls");
        }
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        Self {
            child,
            port: line.trim().parse().unwrap(),
            files,
        }
    }

    /// What it was asked so far.
    fn log(&self) -> String {
        String::from_utf8_lossy(&std::fs::read(self.files.path.join("log")).unwrap()).into_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_mailbox_is_shown_as_folders_and_its_messages_open() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let Some(certificate) = Certificate::new() else {
        return;
    };
    let server = Server::start_with(&certificate, false, &["--size-error", "5"]);
    let world = World::new(plugins, Some(&certificate.cert()));
    let root = world.connection("a", server.port, "tls", USER);

    let error = world.list(&root).unwrap_err();
    assert!(needs_connect(&error), "{error}");
    let (result, asked) = world.connect(&root, &["wrong", PASSWORD]);
    result.unwrap();
    assert_eq!(asked, [false, true]);

    assert_eq!(world.names(&root), ["Big", "INBOX", "Lists"]);
    assert_eq!(world.list(&child(&root, "Big")).unwrap().len(), 1000);
    let inbox = child(&root, "INBOX");
    let names = world.names(&inbox);
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names[0].starts_with("0000-00-00 00.00 Józef - Files_and_ more ["));
    assert!(names[1].starts_with("2026-01-05 10.00 Ann - First ["));
    assert_eq!(names[2], "Entwürfe");

    // The server of this test states sizes that are a little off: reading must
    // still give the whole message.
    let message = child(&inbox, &names[0]);
    let entry = world.registry.resolve(&message).stat(&message).unwrap();
    let contents = world.read(&message);
    assert_eq!(entry.size, Some(contents.len() as u64 + 5));
    assert!(contents.ends_with(b"--b--\r\n"));

    // lcmd opens the message itself.
    assert_ne!(world.names(&inside(&message, "")), Vec::<String>::new());

    // The connection made at first served all of it.
    let log = server.log();
    assert_eq!(log.matches("AUTHENTICATE").count(), 2, "{log}");
    assert!(
        !log.contains(" SELECT ") && !log.contains(" STORE "),
        "{log}"
    );
}

#[test]
fn the_port_of_a_new_connection_follows_the_security() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let world = World::new(plugins, None);
    let fields = &world.systems.available()[0].spec.fields;
    for (security, port) in [("tls", 993), ("starttls", 143)] {
        let given = [("security".to_owned(), json!(security))].into();
        assert_eq!(default_value(fields, "port", &given), Some(json!(port)));
    }
}

#[test]
fn starttls_connects_and_a_stranger_s_certificate_is_asked_about() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let Some(certificate) = Certificate::new() else {
        return;
    };
    let server = Server::start(&certificate, true);
    {
        let world = World::new(plugins, Some(&certificate.cert()));
        let root = world.connection("a", server.port, "starttls", USER);
        world.connect(&root, &[PASSWORD]).0.unwrap();
        assert!(world.names(&root).contains(&"INBOX".to_owned()));
    }
    // Without trusting it, the user is asked first; no means that nothing is sent.
    let logins = server.log().matches("AUTHENTICATE").count();
    let world = World::new(Fixture::new(), None);
    let root = world.connection("b", server.port, "starttls", USER);
    let connect = |user: &Arc<User>| {
        world
            .systems
            .connect(&root, Arc::clone(user) as _, &CancelToken::default())
    };
    let refusing = Arc::new(User::typing(&[PASSWORD]));
    assert!(matches!(connect(&refusing), Err(VfsError::Cancelled)));
    assert_eq!(refusing.asked.lock().unwrap().len(), 0);
    assert_eq!(server.log().matches("AUTHENTICATE").count(), logins);

    let trusting = Arc::new(User {
        choices: Mutex::new(vec!["always"]),
        ..User::typing(&[PASSWORD])
    });
    let connected = connect(&trusting).unwrap();
    let questions = trusting.questions.lock().unwrap();
    let (question, passwords_before) = &questions[0];
    assert_eq!(*passwords_before, 0);
    assert_eq!(question.title, "Certificate not trusted");
    assert!(
        question
            .text
            .contains(&format!("localhost:{} is not trusted", server.port)),
        "{}",
        question.text
    );
    // lcmd keeps "always" with the location: another run of the plugin does not ask.
    assert_eq!(connected.answers.len(), 1);
    let mut kept = world.connections.lock().unwrap()[0].clone();
    kept.answers = connected.answers;
    world.host.stop(ID);
    world.systems.set_connections([kept]);
    let silent = Arc::new(User::typing(&[PASSWORD]));
    connect(&silent).unwrap();
    assert!(silent.questions.lock().unwrap().is_empty());
}

#[test]
fn a_search_on_the_server_opens_as_a_folder() {
    let plugins = Fixture::new();
    if !plugins.python() {
        return;
    }
    let Some(certificate) = Certificate::new() else {
        return;
    };
    let server = Server::start(&certificate, false);
    let world = World::new(plugins, Some(&certificate.cert()));
    let root = world.connection("a", server.port, "tls", USER);
    world.connect(&root, &[PASSWORD]).0.unwrap();
    let user = Arc::new(User {
        form: Some(json!({"text": "Hello", "in": "folder"})),
        ..User::default()
    });
    let opened = world.search(&child(&root, "INBOX"), &user).unwrap();
    assert_eq!(user.asked.lock().unwrap().len(), 0, "the password is known");
    let names = world.names(&opened);
    assert_eq!(names.len(), 1, "{names:?}");
    let contents = world.read(&child(&opened, &names[0]));
    assert!(contents.ends_with(b"Hello\r\n"));

    // The plugin was stopped: the folder still holds the search.
    world.host.stop(ID);
    assert_eq!(world.names(&opened), names);
    assert_eq!(world.read(&child(&opened, &names[0])), contents);
    // It is only read.
    let found = child(&opened, &names[0]);
    world.fails(Delete::new(vec![found]), "read-only");
    assert!(!server.log().contains(" STORE "));
}

/// Two accounts on two servers, connected.
struct Pair {
    world: World,
    /// Keeps the file the plugin trusts.
    _certificate: Certificate,
    a: Server,
    b: Server,
    root_a: Location,
    root_b: Location,
}

impl Pair {
    fn new() -> Option<Self> {
        let plugins = Fixture::new();
        if !plugins.python() {
            return None;
        }
        let certificate = Certificate::new()?;
        let a = Server::start_with(&certificate, false, &["--faults"]);
        let b = Server::start_with(&certificate, false, &["--faults"]);
        let world = World::new(plugins, Some(&certificate.cert()));
        let root_a = world.connection("a", a.port, "tls", USER);
        let root_b = world.connection("b", b.port, "tls", USER);
        world.connect(&root_a, &[PASSWORD]).0.unwrap();
        world.connect(&root_b, &[PASSWORD]).0.unwrap();
        Some(Self {
            world,
            _certificate: certificate,
            a,
            b,
            root_a,
            root_b,
        })
    }

    /// Nothing that removes for good was ever sent.
    fn check_logs(&self) {
        for log in [self.a.log(), self.b.log()] {
            for line in log.lines() {
                let mut words = line.split(' ').skip(1);
                let (first, second) = (words.next(), words.next());
                assert!(
                    !(matches!(first, Some("CLOSE" | "EXPUNGE" | "DELETE"))
                        || first == Some("UID") && second == Some("EXPUNGE")),
                    "{line}"
                );
            }
        }
    }
}

#[test]
fn imap_copies_between_two_accounts_are_exact() {
    let Some(pair) = Pair::new() else {
        return;
    };
    let world = &pair.world;
    let (odd_a, odd_b) = (child(&pair.root_a, "Odd"), child(&pair.root_b, "INBOX"));
    let message = world.find(&odd_a, "2026-01-06 10.00 (no sender) - odd");
    let contents = world.read(&message);
    assert!(contents.len() > 4_000_000 && contents.windows(9).any(|w| w == b"bare\nline"));

    // One message, and several marked ones.
    world.done(Copy::new(vec![message.clone()], odd_b.clone()));
    let copied = world.find(&odd_b, "2026-01-06 10.00 (no sender) - odd");
    assert_eq!(world.read(&copied), contents);
    assert_eq!(
        PluginPlace::of(&copied).unwrap().path.last(),
        PluginPlace::of(&message).unwrap().path.last()
    );

    let inbox = child(&pair.root_a, "INBOX");
    let marked = vec![
        world.find(&inbox, "0000-00-00 00.00 Józef"),
        world.find(&inbox, "2026-01-05 10.00 Ann"),
    ];
    let full = child(&pair.root_b, "Big");
    let before = world.names(&full).len();
    world.done(Copy::new(marked.clone(), full.clone()));
    assert_eq!(world.names(&full).len(), before + 2);
    // Again: they exist, and skipping them leaves all as it is.
    let (outcome, errors) = world.job(Copy::new(marked, full.clone()), None);
    assert!(errors.is_empty(), "{outcome:?} {errors:?}");
    assert_eq!(world.names(&full).len(), before + 2);

    // A mail folder with its subfolder, into a folder.
    let target = child(&pair.root_b, "Kept");
    world.done(Copy::new(vec![inbox.clone()], target.clone()));
    let copy = child(&target, "INBOX");
    assert_eq!(world.names(&copy), world.names(&inbox));
    assert_eq!(
        world.names(&child(&copy, "Entwürfe")),
        world.names(&child(&inbox, "Entwürfe"))
    );
    pair.check_logs();
}

#[test]
fn imap_copies_within_an_account_and_from_and_to_files() {
    let Some(pair) = Pair::new() else {
        return;
    };
    let world = &pair.world;
    let inbox = child(&pair.root_a, "INBOX");
    let message = world.find(&inbox, "2026-01-05 10.00 Ann");
    let drafts = child(&inbox, "Entwürfe");
    world.done(Copy::new(vec![message.clone()], drafts.clone()));
    let copy = world.find(&drafts, "2026-01-05 10.00 Ann");
    assert_eq!(world.read(&copy), world.read(&message));
    let log = pair.a.log();
    assert!(
        log.contains("UID COPY 3 ") && !log.contains(" APPEND "),
        "{log}"
    );

    // A file with bare line feeds goes in with CR LF, and comes out so.
    let files = folder();
    let local = files.path.join("note.eml");
    std::fs::write(&local, "Subject: local\nMessage-ID: <l@x>\n\nbody\n").unwrap();
    let empty = child(&pair.root_b, "Kept");
    world.done(Copy::new(vec![Location::local(&local)], empty.clone()));
    let stored = world.find(&empty, "0000-00-00 00.00 (no sender) - local");
    let expected = b"Subject: local\r\nMessage-ID: <l@x>\r\n\r\nbody\r\n";
    assert_eq!(world.read(&stored), expected);
    // The name written is still answered for.
    assert_eq!(world.read(&child(&empty, "note.eml")), expected);
    let back = folder();
    world.done(Copy::new(vec![stored.clone()], Location::local(&back.path)));
    let name = PluginPlace::of(&stored)
        .unwrap()
        .path
        .last()
        .unwrap()
        .clone();
    assert_eq!(std::fs::read(back.path.join(name)).unwrap(), expected);

    // Not a message.
    std::fs::write(&local, "only text\n").unwrap();
    let other = child(&pair.root_b, "INBOX");
    let before = world.names(&other);
    std::fs::rename(&local, files.path.join("text.eml")).unwrap();
    world.fails(
        Copy::new(
            vec![Location::local(files.path.join("text.eml"))],
            other.clone(),
        ),
        "not an e-mail message",
    );
    assert_eq!(world.names(&other), before);
}

#[test]
fn imap_moves_flag_the_source_only_after_the_target_has_the_message() {
    let Some(pair) = Pair::new() else {
        return;
    };
    let world = &pair.world;
    let inbox = child(&pair.root_a, "INBOX");
    let message = world.find(&inbox, "2026-01-05 10.00 Ann");
    let kept = world.names(&inbox);

    // A full mailbox, a connection lost while the message is sent, and a cancel
    // before it is sent: nothing is marked.
    let move_to = |name: &str| Move::new(vec![message.clone()], child(&pair.root_b, name));
    world.fails(move_to("Full"), "full");
    world.fails(move_to("Lost"), "lost");
    let at_once = || true;
    let (outcome, errors) = world.job(move_to("Slow"), Some(&at_once));
    assert!(
        matches!(outcome, Outcome::Cancelled),
        "{outcome:?} {errors:?}"
    );
    assert_eq!(world.names(&inbox), kept);
    assert!(!pair.a.log().contains(" STORE "));

    // Cancelled while the server takes the message: it may arrive all the same,
    // and does here. The source is not marked, as the target did not confirm.
    let odd = child(&pair.root_a, "Odd");
    let large = world.find(&odd, "2026-01-06");
    let slow = child(&pair.root_b, "Slow");
    let waiting = || pair.b.log().contains("APPEND \"Slow\"");
    let (outcome, errors) = world.job(Move::new(vec![large.clone()], slow.clone()), Some(&waiting));
    assert!(
        matches!(outcome, Outcome::Cancelled),
        "{outcome:?} {errors:?}"
    );
    assert_eq!(world.names(&odd).len(), 1);
    assert!(!pair.a.log().contains(" STORE "));
    let begin = Instant::now();
    while world.names(&slow).is_empty() {
        assert!(begin.elapsed() < PATIENCE, "the message never arrived");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Trying again finds it there: no second one. (The job skips it.)
    let (outcome, errors) = world.job(Move::new(vec![large], slow.clone()), None);
    assert!(errors.is_empty(), "{outcome:?} {errors:?}");
    assert_eq!(world.names(&slow).len(), 1);
    assert_eq!(world.names(&odd).len(), 1);

    // The same for a file of this computer, stored under the name it had.
    let files = folder();
    let note = files.path.join("note.eml");
    std::fs::write(
        &note,
        "Subject: late\r\nMessage-ID: <late@x>\r\n\r\nbody\r\n",
    )
    .unwrap();
    let before = pair.b.log().matches("APPEND \"Slow\"").count();
    let again = || pair.b.log().matches("APPEND \"Slow\"").count() > before;
    let (outcome, errors) = world.job(
        Move::new(vec![Location::local(&note)], slow.clone()),
        Some(&again),
    );
    assert!(
        matches!(outcome, Outcome::Cancelled),
        "{outcome:?} {errors:?}"
    );
    assert!(note.exists());
    let begin = Instant::now();
    while world.names(&slow).len() < 2 {
        assert!(begin.elapsed() < PATIENCE, "the message never arrived");
        std::thread::sleep(Duration::from_millis(100));
    }
    let (outcome, errors) = world.job(Copy::new(vec![Location::local(&note)], slow.clone()), None);
    assert!(errors.is_empty(), "{outcome:?} {errors:?}");
    assert_eq!(world.names(&slow).len(), 2);

    // Stored, but the answer is lost: it is found, so the move is done.
    world.done(move_to("Stored-then-lost"));
    assert_eq!(world.names(&inbox).len(), kept.len() - 1);
    assert_eq!(
        world.names(&child(&pair.root_b, "Stored-then-lost")).len(),
        1
    );

    // Within one account: UID COPY, then the flag.
    let other = world.find(&inbox, "0000-00-00 00.00 Józef");
    let drafts = child(&inbox, "Entwürfe");
    world.done(Move::new(vec![other], drafts.clone()));
    assert_eq!(world.names(&inbox), ["Entwürfe"]);
    assert_eq!(world.names(&drafts).len(), 2);
    pair.check_logs();
}

#[test]
fn imap_deleting_marks_messages_and_keeps_folders() {
    let Some(pair) = Pair::new() else {
        return;
    };
    let world = &pair.world;
    let inbox = child(&pair.root_a, "INBOX");
    let message = world.find(&inbox, "2026-01-05 10.00 Ann");
    let name = PluginPlace::of(&message)
        .unwrap()
        .path
        .last()
        .unwrap()
        .clone();
    world.done(Delete::new(vec![message.clone()]));
    assert!(!world.names(&inbox).contains(&name));

    // A connection that shows them has it with a mark, and can copy it out.
    let shown = world.connection_with("c", pair.a.port, "tls", USER, true);
    world.connect(&shown, &[PASSWORD]).0.unwrap();
    let inbox_shown = child(&shown, "INBOX");
    let marked = world.find(&inbox_shown, "2026-01-05 10.00 Ann");
    assert!(
        PluginPlace::of(&marked)
            .unwrap()
            .path
            .last()
            .unwrap()
            .ends_with(" (deleted).eml")
    );
    let files = folder();
    world.done(Copy::new(
        vec![marked.clone()],
        Location::local(&files.path),
    ));
    world.fails(Delete::new(vec![marked]), "marked as deleted already");

    // A mail folder is neither deleted nor moved away: refused before anything is
    // touched, also with a message before it in the selection.
    let odd = child(&pair.root_a, "Odd");
    let drafts = child(&inbox, "Entwürfe");
    let message = world.find(&inbox, "0000-00-00 00.00 Józef");
    let stores = pair.a.log().matches(" STORE ").count();
    let held = (world.names(&odd), world.names(&drafts));
    let there = world.names(&child(&pair.root_b, "Kept"));
    for folder in [&odd, &drafts] {
        let selection = vec![message.clone(), folder.clone()];
        world.fails(
            Delete::permanent(selection.clone()),
            "cannot be deleted here",
        );
        world.fails(
            Move::new(selection, child(&pair.root_b, "Kept")),
            "cannot be moved from here",
        );
    }
    assert_eq!(pair.a.log().matches(" STORE ").count(), stores);
    assert_eq!((world.names(&odd), world.names(&drafts)), held);
    assert_eq!(world.names(&child(&pair.root_b, "Kept")), there);

    // Copying folders out works.
    world.done(Copy::new(vec![odd], child(&pair.root_b, "Kept")));
    assert_eq!(
        world
            .names(&child(&child(&pair.root_b, "Kept"), "Odd"))
            .len(),
        held.0.len()
    );
    pair.check_logs();
}

/// Dovecot as this user, with two accounts and their mail in a folder of its own.
struct Dovecot {
    program: PathBuf,
    files: Folder,
    child: Child,
    port: u16,
}

impl Dovecot {
    /// `None` where it is not installed.
    fn start(certificate: &Certificate) -> Option<Self> {
        let Some(program) = ["/usr/sbin/dovecot", "/usr/bin/dovecot"]
            .map(PathBuf::from)
            .into_iter()
            .find(|path| path.is_file())
        else {
            eprintln!("SKIPPED: Dovecot is not installed, the IMAP plugin was not tested with it");
            return None;
        };
        let id = |what| {
            let output = Command::new("id").arg(what).output().unwrap();
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let (user, group) = (id("-un"), id("-gn"));
        let files = folder();
        let base = files.path.display().to_string();
        // A port that was free a moment ago.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config = format!(
            "dovecot_config_version = 2.4.0\n\
             dovecot_storage_version = 2.4.0\n\
             base_dir = {base}/run\n\
             state_dir = {base}/state\n\
             log_path = {base}/log\n\
             default_internal_user = {user}\n\
             default_internal_group = {group}\n\
             default_login_user = {user}\n\
             protocols = imap\n\
             listen = 127.0.0.1\n\
             ssl = required\n\
             ssl_server_cert_file = {cert}\n\
             ssl_server_key_file = {key}\n\
             mail_driver = maildir\n\
             mail_path = {base}/mail/%{{user}}\n\
             namespace inbox {{\n  inbox = yes\n  separator = /\n}}\n\
             passdb static {{\n  password = {password}\n}}\n\
             userdb static {{\n  fields {{\n    uid = {uid}\n    gid = {gid}\n    \
             home = {base}/home/%{{user}}\n  }}\n}}\n\
             service anvil {{\n  chroot =\n}}\n\
             service imap-login {{\n  chroot =\n  inet_listener imap {{\n    port = 0\n  }}\n  \
             inet_listener imaps {{\n    port = {port}\n    ssl = yes\n  }}\n}}\n",
            cert = certificate.cert().display(),
            key = certificate.key().display(),
            password = DOVECOT_PASSWORD,
            uid = id("-u"),
            gid = id("-g"),
        );
        std::fs::write(files.path.join("dovecot.conf"), config).unwrap();
        let child = Command::new(&program)
            .arg("-F")
            .arg("-c")
            .arg(files.path.join("dovecot.conf"))
            .spawn()
            .unwrap();
        let mut dovecot = Self {
            program,
            files,
            child,
            port,
        };
        let begin = Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                dovecot.child.try_wait().unwrap().is_none() && begin.elapsed() < PATIENCE,
                "Dovecot does not start: {}",
                std::fs::read_to_string(dovecot.files.path.join("log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(dovecot)
    }
}

impl Drop for Dovecot {
    fn drop(&mut self) {
        let _ = Command::new(&self.program)
            .arg("-c")
            .arg(self.files.path.join("dovecot.conf"))
            .arg("stop")
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const DOVECOT_PASSWORD: &str = "swordfish";

#[test]
#[allow(clippy::too_many_lines)]
fn imap_with_dovecot_copies_moves_and_marks() {
    if !Fixture::new().python() {
        return;
    }
    let Some(certificate) = Certificate::new() else {
        return;
    };
    let Some(dovecot) = Dovecot::start(&certificate) else {
        return;
    };
    let open = |world: &World, id: &str, user: &str, show_deleted: bool| {
        let root = world.connection_with(id, dovecot.port, "tls", user, show_deleted);
        let (result, _) = world.connect(&root, &[DOVECOT_PASSWORD]);
        let log = || std::fs::read_to_string(dovecot.files.path.join("log")).unwrap_or_default();
        result.unwrap_or_else(|error| panic!("{error}: {}", log()));
        root
    };
    let files = folder();
    let local = |name: &str, contents: &[u8]| {
        let path = files.path.join(name);
        std::fs::write(&path, contents).unwrap();
        Location::local(path)
    };
    // 8-bit text, a very long line and an attachment of several megabytes.
    let mut large = b"Subject: large\r\nDate: Tue, 06 Jan 2026 10:00:00 +0000\r\n\
        Message-ID: <large@x>\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
        --b\r\n\r\n\xff\xfe 8 bits\r\n"
        .to_vec();
    large.extend(b"long ".repeat(40_000));
    large.extend(b"\r\n--b\r\n\r\n");
    large.extend(b"0123456789abcdefghijklmnopqrstuvwxyz\r\n".repeat(100_000));
    large.extend(b"--b--\r\n");
    let bare = b"Subject: bare\nMessage-ID: <bare@x>\n\nline\n";
    let as_stored = b"Subject: bare\r\nMessage-ID: <bare@x>\r\n\r\nline\r\n";
    let names = |world: &World, folder: &Location| world.names(folder);

    {
        let world = World::new(Fixture::new(), Some(&certificate.cert()));
        let a = open(&world, "a", "ann", false);
        let b = open(&world, "b", "ben", false);
        let (inbox_a, inbox_b) = (child(&a, "INBOX"), child(&b, "INBOX"));

        // From files, and back.
        world.done(Copy::new(
            vec![local("large.eml", &large), local("bare.eml", bare)],
            inbox_a.clone(),
        ));
        let message = world.find(&inbox_a, "2026-01-06 10.00 (no sender) - large");
        assert_eq!(world.read(&message), large);
        let small = world.find(&inbox_a, "0000-00-00 00.00 (no sender) - bare");
        assert_eq!(world.read(&small), as_stored);
        let back = folder();
        world.done(Copy::new(
            vec![message.clone()],
            Location::local(&back.path),
        ));
        let written = PluginPlace::of(&message).unwrap().path.pop().unwrap();
        assert_eq!(std::fs::read(back.path.join(written)).unwrap(), large);

        // New folders, and a message copied within the account.
        let work = child(&inbox_a, "Prace ważne");
        world.done(Copy::new(vec![message.clone()], {
            world.registry.resolve(&work).create_dir(&work).unwrap();
            work.clone()
        }));
        let sub = child(&work, "Sub");
        world.registry.resolve(&sub).create_dir(&sub).unwrap();
        world.done(Copy::new(vec![small.clone()], sub.clone()));

        // A mail folder with its subfolder, to the other account; then again.
        world.done(Copy::new(vec![work.clone()], inbox_b.clone()));
        let copy = child(&inbox_b, "Prace ważne");
        assert_eq!(names(&world, &copy), names(&world, &work));
        assert_eq!(names(&world, &child(&copy, "Sub")), names(&world, &sub));
        assert_eq!(world.read(&world.find(&copy, "2026-01-06")), large);
        let (outcome, errors) = world.job(Copy::new(vec![work.clone()], inbox_b.clone()), None);
        assert!(errors.is_empty(), "{outcome:?} {errors:?}");
        assert_eq!(names(&world, &copy).len(), 2);

        // Several messages moved between the accounts.
        world.done(Move::new(
            vec![message.clone(), small.clone()],
            inbox_b.clone(),
        ));
        assert_eq!(names(&world, &inbox_a), ["Prace ważne"]);
        assert_eq!(world.read(&world.find(&inbox_b, "2026-01-06")), large);

        // Searched by the server, the text as a literal.
        let user = Arc::new(User {
            form: Some(json!({"text": "8 bits", "in": "all", "since": "2000-01-01"})),
            ..User::default()
        });
        let found = world.search(&inbox_b, &user).unwrap();
        // Every folder that holds it, under names of its own.
        let hits = world.names(&found);
        assert!(hits.len() > 1, "{hits:?}");
        for name in hits {
            assert_eq!(world.read(&child(&found, &name)), large);
        }

        // Deleted.
        world.done(Delete::new(vec![world.find(&inbox_b, "2026-01-06")]));
        assert_eq!(names(&world, &inbox_b).len(), 2);

        // A mail folder stays.
        let kept = names(&world, &copy);
        world.fails(
            Delete::permanent(vec![copy.clone()]),
            "cannot be deleted here",
        );
        world.fails(
            Move::new(vec![copy.clone()], inbox_a.clone()),
            "cannot be moved from here",
        );
        assert_eq!(names(&world, &copy), kept);

        // A move cancelled at once keeps its source; again, one copy arrives.
        let moving = world.find(&copy, "2026-01-06");
        let target = child(&inbox_b, "Cancelled");
        world.registry.resolve(&target).create_dir(&target).unwrap();
        let at_once = || true;
        let (outcome, errors) = world.job(
            Move::new(vec![moving.clone()], target.clone()),
            Some(&at_once),
        );
        assert!(
            matches!(outcome, Outcome::Cancelled),
            "{outcome:?} {errors:?}"
        );
        assert_eq!(names(&world, &copy), kept);
        let (outcome, errors) = world.job(Copy::new(vec![moving], target.clone()), None);
        assert!(errors.is_empty(), "{outcome:?} {errors:?}");
        assert_eq!(names(&world, &target).len(), 1);
    }

    // The plugin has ended: what it marked is still there, with the mark.
    let world = World::new(Fixture::new(), Some(&certificate.cert()));
    let b = open(&world, "b", "ben", true);
    let inbox = child(&b, "INBOX");
    let marked = world.find(&inbox, "2026-01-06");
    assert!(
        PluginPlace::of(&marked)
            .unwrap()
            .path
            .last()
            .unwrap()
            .ends_with(" (deleted).eml")
    );
    assert_eq!(world.read(&marked), large);
    let a = open(&world, "a", "ann", true);
    let inbox = child(&a, "INBOX");
    assert_eq!(
        names(&world, &inbox)
            .iter()
            .filter(|name| name.ends_with(" (deleted).eml"))
            .count(),
        2
    );
}
