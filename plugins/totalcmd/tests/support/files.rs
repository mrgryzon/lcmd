//! The adapter with one of the file system plugins of the tests (`test_wfx/`), as places of
//! lcmd.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcmd_core::jobs::{Answer, JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::plugins::{
    ChoiceQuestion, GivenPassword, HostOptions, Origin, PasswordQuestion, PluginFileSystemOptions,
    PluginFileSystems, PluginFolder, PluginHost, PluginPlace, Questions,
};
use lcmd_core::vfs::VfsRegistry;
use lcmd_core::vfs::plugin::SCHEME;
use lcmd_core::{BasicPlatform, CancelToken, Entry, Location, Password, Vfs, VfsError, WriteOpts};
use serde_json::Value;

use super::{example, folder, install_with, wait_until};

/// The library Cargo has built from `test_wfx/<kind>.rs`.
pub fn file_library(kind: &str) -> PathBuf {
    example(&format!("testwfx_{kind}"))
}

pub struct Files {
    pub root: PathBuf,
    pub systems: PluginFileSystems,
    pub registry: Arc<VfsRegistry>,
    pub vfs: Arc<dyn Vfs>,
    /// The root of the plugin's place.
    pub place: Location,
    kind: String,
    /// Removes `root`.
    _guard: Box<dyn Send + Sync>,
}

impl Files {
    /// The plugin of this kind with these files (`test_wfx/common.rs`).
    pub fn new(kind: &str, tree: &Value) -> Self {
        Self::with(kind, tree, &serde_json::json!({}), |_| {})
    }

    /// With further settings of the plugin and changes to the options of the host.
    pub fn with(
        kind: &str,
        tree: &Value,
        settings: &Value,
        change: impl FnOnce(&mut HostOptions),
    ) -> Self {
        Self::from_library(&file_library(kind), kind, tree, settings, change)
    }

    pub fn from_library(
        library: &Path,
        kind: &str,
        tree: &Value,
        settings: &Value,
        change: impl FnOnce(&mut HostOptions),
    ) -> Self {
        let (root, guard) = folder();
        let plugins = root.join("plugins");
        let plugin = root.join(format!("{kind}.wfx"));
        std::fs::copy(library, &plugin).unwrap();
        install_with(&plugin, &plugins, &[]);
        let id = format!("totalcmd.{kind}");
        let saved = plugins.join(&id).join("settings");
        std::fs::create_dir_all(&saved).unwrap();
        let mut settings = settings.clone();
        settings["tree"] = tree.clone();
        settings["log"] = root.join("log").to_str().unwrap().into();
        std::fs::write(saved.join("fsplugin.ini"), settings.to_string()).unwrap();

        let folders = vec![PluginFolder {
            path: plugins,
            origin: Origin::User,
        }];
        let mut options = HostOptions::new(folders, "0.0.0");
        options.times.pause = Duration::from_millis(1);
        options.times.pause_limit = Duration::from_millis(1);
        options.failure_limit = 1000;
        change(&mut options);
        let systems = PluginFileSystems::new(
            Arc::new(PluginHost::new(options)),
            PluginFileSystemOptions::default(),
        );
        for plugin in systems.host().plugins() {
            assert!(plugin.manifest.is_ok(), "{plugin:?}");
        }
        systems.set_enabled([id.clone()]);
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme(SCHEME, systems.vfs());
        Self {
            root,
            vfs: systems.vfs(),
            systems,
            registry,
            place: Location::Remote {
                uri: PluginPlace::root(&id, "wfx", None).to_uri(),
            },
            kind: kind.to_owned(),
            _guard: guard,
        }
    }

    fn id(&self) -> String {
        format!("totalcmd.{}", self.kind)
    }

    pub fn is_running(&self) -> bool {
        self.systems.host().status(&self.id()).running
    }

    /// From now on lcmd gives up soon on a plugin that gives no sign of life.
    pub fn be_impatient(&self) {
        let manifest = self
            .root
            .join("plugins")
            .join(self.id())
            .join("plugin.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        let plugin = format!("\"plugin/{}.wfx\"", self.kind);
        let impatient = format!("{plugin}, \"--patience\", \"0\"");
        std::fs::write(&manifest, text.replace(&plugin, &impatient)).unwrap();
        self.systems.host().rescan();
    }

    /// The lines the plugin has logged.
    pub fn log(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.root.join("log")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    pub fn has_logged(&self, line: &str) -> bool {
        self.log().iter().any(|logged| logged == line)
    }

    pub fn list(&self, location: &Location) -> Result<Vec<Entry>, VfsError> {
        let mut all = Vec::new();
        self.vfs
            .read_dir(location, &CancelToken::default(), &mut |chunk| {
                all.extend(chunk);
            })?;
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    pub fn names(&self, location: &Location) -> Vec<String> {
        let entries = self.list(location).unwrap();
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    pub fn read(&self, location: &Location) -> Result<String, VfsError> {
        let mut text = String::new();
        self.vfs
            .open_read(location)?
            .read_to_string(&mut text)
            .map_err(|error| VfsError::from_io(location, error))?;
        Ok(text)
    }

    pub fn write(&self, location: &Location, text: &str) -> Result<(), VfsError> {
        let mut writer = self.vfs.open_write(location, WriteOpts)?;
        writer
            .write_all(text.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|error| VfsError::from_io(location, error))
    }

    /// Runs a job; `Abort` is the answer to its questions.
    pub fn job(&self, operation: impl Operation + 'static) -> Outcome {
        self.job_cancelled_when(operation, None)
    }

    /// The same, and cancels it once the plugin has logged this line.
    pub fn job_cancelled_when(
        &self,
        operation: impl Operation + 'static,
        line: Option<&str>,
    ) -> Outcome {
        let manager =
            JobManager::with_services(1, Arc::clone(&self.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        if let Some(line) = line {
            wait_until(|| self.has_logged(line));
            manager.cancel(id);
        }
        loop {
            let event = receiver.recv_timeout(Duration::from_secs(60));
            match event.unwrap_or_else(|error| panic!("{error}: {:?}", self.log())) {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return outcome,
                JobEvent::Question { reply, .. } => reply.send(Answer::Abort).unwrap(),
                _ => {}
            }
        }
    }

    pub fn connect(&self, user: &Arc<User>) -> Result<(), VfsError> {
        let user = Arc::<User>::clone(user);
        self.systems
            .connect(&self.place, user, &CancelToken::default())
            .map(drop)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        self.systems.host().shutdown();
    }
}

pub fn child(folder: &Location, name: &str) -> Location {
    let mut place = PluginPlace::of(folder).unwrap();
    for name in name.split('/') {
        place = place.child(name);
    }
    Location::Remote {
        uri: place.to_uri(),
    }
}

/// Answers questions from a list, and remembers them.
#[derive(Default)]
pub struct User {
    passwords: Mutex<Vec<&'static str>>,
    choice: Option<&'static str>,
    /// The texts of the questions for a password, and whether the last one was wrong.
    pub asked: Mutex<Vec<(String, bool)>>,
    /// The texts of the other questions, and the last choice offered.
    pub chosen: Mutex<Vec<(String, String)>>,
    /// How many choices each of them had.
    pub offered: Mutex<Vec<usize>>,
}

impl User {
    pub fn typing(passwords: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            passwords: Mutex::new(passwords.iter().rev().copied().collect()),
            ..Self::default()
        })
    }

    pub fn choosing(choice: &'static str) -> Arc<Self> {
        Arc::new(Self {
            choice: Some(choice),
            ..Self::default()
        })
    }
}

impl Questions for User {
    fn password(&self, question: &PasswordQuestion, _: &CancelToken) -> Option<GivenPassword> {
        let prompt = question.prompt.clone().unwrap_or_default();
        self.asked.lock().unwrap().push((prompt, question.wrong));
        let password = self.passwords.lock().unwrap().pop()?;
        Some(GivenPassword::for_now(Password::new(password)))
    }

    fn choose(&self, question: &ChoiceQuestion, _: &CancelToken) -> Option<String> {
        let first = question.choices[0].label.clone();
        self.offered.lock().unwrap().push(question.choices.len());
        let mut chosen = self.chosen.lock().unwrap();
        chosen.push((question.text.clone(), first));
        self.choice.map(str::to_owned)
    }
}
