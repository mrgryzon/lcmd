//! Commands of plugins ("Commands" in `docs/PLUGIN_PROTOCOL.md`): which there
//! are, what they are for, and the job that runs one.
//!
//! The app registers [`commands`] with its command registry, asks [`applies`]
//! before it offers one for what is marked or focused, and submits a
//! [`PluginCommandRun`] to the job queue. Everything a plugin answers is checked
//! here before it gets to the app.

use std::collections::HashMap;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_plugin_host::protocol::command::{
    self, CommandSpec, Folder, FolderRef, Item, MAX_ITEMS, PlaceRef, RunParams, RunReply, Target,
};
use lcmd_plugin_host::protocol::form::{FormReply, FormRequest};
use lcmd_plugin_host::protocol::message::{AskParams, PasswordParams, Progress};
use lcmd_plugin_host::protocol::{ErrorCode, ErrorReply, Manifest};
use lcmd_plugin_host::{Callbacks, Event, PluginError, PluginHost, Problem, clean_text};

use crate::i18n::gettext;
use crate::jobs::{JobCtx, JobKind, JobPhase, JobProgress, Operation, Outcome, Plan};
use crate::secret::Password;
use crate::vfs::plugin::{
    AnswerMemory, ChoiceQuestion, CommandForms, CommandPlace, PasswordQuestion, PluginFileSystems,
    PluginPlace, Questions,
};
use crate::vfs::{CancelToken, ReadSeek, VfsRegistry};
use crate::{Entry, Location};

/// How often at most the progress of a plugin is passed on.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// The parts of a progress bar.
const PROGRESS_SCALE: u64 = 10_000;

/// A command of a plugin that is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommand {
    /// The id of the plugin.
    pub plugin: String,
    /// Its name, in the language of lcmd.
    pub plugin_name: String,
    /// In the language of lcmd.
    pub title: String,
    /// In the language of lcmd.
    pub description: Option<String>,
    pub spec: CommandSpec,
}

impl PluginCommand {
    /// The id of the command in lcmd, `plugin.<plugin>.<command>`.
    #[must_use]
    pub fn command_id(&self) -> String {
        format!("plugin.{}.{}", self.plugin, self.spec.id)
    }
}

/// The commands of the plugins of `host` for which `enabled` says yes and that
/// can run on this system, by plugin id and then in the order of the manifest.
/// Starts none.
#[must_use]
pub fn commands(host: &PluginHost, enabled: impl Fn(&str) -> bool) -> Vec<PluginCommand> {
    let language = host.language();
    let mut commands = Vec::new();
    for found in host.plugins() {
        let Ok(manifest) = &found.manifest else {
            continue;
        };
        if !enabled(&found.id) || manifest.program().is_none() {
            continue;
        }
        let plugin_name = clean_text(&found.name(language));
        commands.extend(manifest.commands().into_iter().map(|spec| PluginCommand {
            plugin: found.id.clone(),
            plugin_name: plugin_name.clone(),
            title: clean_text(spec.title_in(language)),
            description: spec.description_in(language).map(clean_text),
            spec,
        }));
    }
    commands
}

/// Why a command cannot run on what is marked or focused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NeedsItems,
    NeedsFiles,
    NeedsFolders,
    /// Not all files have a suffix or type the command is for.
    WrongType,
    NeedsLocal,
    TooMany,
}

impl Refusal {
    /// A sentence for the user.
    #[must_use]
    pub fn message(self) -> String {
        match self {
            Self::NeedsItems => gettext("Mark or select a file or folder first"),
            Self::NeedsFiles => gettext("This command works on files only"),
            Self::NeedsFolders => gettext("This command works on folders only"),
            Self::WrongType => gettext("This command does not work on this type of file"),
            Self::NeedsLocal => gettext("This command needs files on this computer"),
            Self::TooMany => gettext("Too many items are marked for this command"),
        }
    }
}

/// The path of a local file or folder, when a plugin can be told it.
fn local_path(location: &Location) -> Option<String> {
    match location {
        Location::Local(path) => path.to_str().map(str::to_owned),
        _ => None,
    }
}

/// Whether the command can run on `items` (marked or focused) in `folder`.
/// `mime` guesses the MIME type of a file from its name.
pub fn applies(
    spec: &CommandSpec,
    folder: &Location,
    items: &[Arc<Entry>],
    mime: &dyn Fn(&str) -> Option<String>,
) -> Result<(), Refusal> {
    if spec.target == Target::None {
        return if spec.local && local_path(folder).is_none() {
            Err(Refusal::NeedsLocal)
        } else {
            Ok(())
        };
    }
    if items.is_empty() {
        return Err(Refusal::NeedsItems);
    }
    if items.len() > MAX_ITEMS {
        return Err(Refusal::TooMany);
    }
    match spec.target {
        Target::Files if items.iter().any(|entry| entry.is_dir_like()) => {
            return Err(Refusal::NeedsFiles);
        }
        Target::Folders if !items.iter().all(|entry| entry.is_dir_like()) => {
            return Err(Refusal::NeedsFolders);
        }
        _ => {}
    }
    let filtered = !spec.suffixes.is_empty() || !spec.mime_types.is_empty();
    let fits = |entry: &Arc<Entry>| {
        let name = entry.name.to_string_lossy();
        let lower = name.to_lowercase();
        spec.suffixes
            .iter()
            .any(|suffix| lower.len() > suffix.len() && lower.ends_with(suffix.as_str()))
            || (!spec.mime_types.is_empty()
                && entry
                    .content_type
                    .clone()
                    .or_else(|| mime(&name))
                    .is_some_and(|found| spec.mime_types.contains(&found)))
    };
    if filtered && !items.iter().all(fits) {
        return Err(Refusal::WrongType);
    }
    if spec.local
        && items
            .iter()
            .any(|entry| local_path(&entry.location).is_none())
    {
        return Err(Refusal::NeedsLocal);
    }
    Ok(())
}

/// What a command runs on: the panels when it was started.
#[derive(Clone, Debug)]
pub struct CommandContext {
    pub folder: Location,
    /// The marked items, or the focused one.
    pub items: Vec<Arc<Entry>>,
    pub other_folder: Location,
}

/// The place of `plugin` that `location` is in.
fn place_of(plugin: &str, location: &Location) -> Option<PlaceRef> {
    let place = PluginPlace::of(location).filter(|place| place.plugin == plugin)?;
    Some(PlaceRef {
        path: place.request_path(),
        scheme: place.scheme,
        connection: place.connection,
        settings: None,
    })
}

fn folder_of(plugin: &str, location: &Location) -> Folder {
    Folder {
        name: crate::location_name(location)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: local_path(location),
        place: place_of(plugin, location),
    }
}

/// The parameters of the request, and the files it may `read` (the source `n`
/// is the file `n - 1`).
fn params(
    command: &PluginCommand,
    context: &CommandContext,
    language: &str,
) -> (RunParams, Vec<Location>) {
    let mut sources = Vec::new();
    let items = if command.spec.target == Target::None {
        Vec::new()
    } else {
        context
            .items
            .iter()
            .map(|entry| {
                let folder = entry.is_dir_like();
                let path = local_path(&entry.location);
                let source = (path.is_none() && !folder).then(|| {
                    sources.push(entry.location.clone());
                    u32::try_from(sources.len()).unwrap_or(u32::MAX)
                });
                Item {
                    name: entry.name.to_string_lossy().into_owned(),
                    folder,
                    size: entry.size.filter(|_| !folder),
                    modified: entry
                        .modified
                        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                        .map(|since| since.as_secs_f64()),
                    path,
                    source,
                }
            })
            .collect()
    };
    let params = RunParams {
        command: command.spec.id.clone(),
        folder: folder_of(&command.plugin, &context.folder),
        items,
        other_folder: folder_of(&command.plugin, &context.other_folder),
        language: language.to_owned(),
    };
    (params, sources)
}

/// What a command answered, checked and safe to show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandAnswer {
    /// One line, for a notification.
    pub message: Option<String>,
    /// A longer result in lines.
    pub text: Option<String>,
    /// Folders to read again.
    pub refresh: Vec<Location>,
    /// A folder to open in the panel.
    pub open: Option<Location>,
    /// Names to select in `open`, or in the folder the command ran in.
    pub select: Vec<String>,
}

/// Plain text in lines, without what could change how text around it looks.
fn clean_block(text: &str) -> Option<String> {
    let text: String = text
        .chars()
        .filter(|c| {
            matches!(c, '\n' | '\t')
                || !(c.is_control()
                    || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
        })
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

/// The folder a plugin names: an absolute local path, or a place of its own.
fn location_of(manifest: &Manifest, folder: &FolderRef) -> Result<Location, &'static str> {
    if let Some(path) = &folder.path {
        let path = std::path::Path::new(path);
        return if path.is_absolute() {
            Ok(Location::local(path))
        } else {
            Err("a path is not absolute")
        };
    }
    let place = folder.place.as_ref().ok_or("a folder without a path")?;
    let system = manifest
        .file_systems()
        .into_iter()
        .find(|system| system.scheme == place.scheme)
        .ok_or("a place of a kind the plugin does not have")?;
    if system.fields.is_empty() != place.connection.is_none() {
        return Err("a place with a connection that does not fit its kind");
    }
    let place = PluginPlace {
        plugin: manifest.id.clone(),
        scheme: place.scheme.clone(),
        connection: place.connection.clone(),
        path: place
            .path
            .split('/')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
    };
    let uri = place.to_uri();
    if PluginPlace::parse(&uri).is_none() {
        return Err("a place that is not valid");
    }
    Ok(Location::Remote { uri })
}

fn answer(manifest: &Manifest, reply: RunReply) -> Result<CommandAnswer, &'static str> {
    Ok(CommandAnswer {
        message: reply
            .message
            .as_deref()
            .map(clean_text)
            .filter(|message| !message.is_empty()),
        text: reply.text.as_deref().and_then(clean_block),
        refresh: reply
            .refresh
            .iter()
            .map(|folder| location_of(manifest, folder))
            .collect::<Result<_, _>>()?,
        open: reply
            .open
            .as_ref()
            .map(|folder| location_of(manifest, folder))
            .transpose()?,
        select: reply.select,
    })
}

/// The choices a user told lcmd to remember, until it ends: by plugin and key.
pub type RememberedChoices = Arc<Mutex<HashMap<(String, String), String>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Answers what the plugin asks while it runs a command.
struct Asked {
    plugin: String,
    plugin_name: String,
    title: String,
    registry: Arc<VfsRegistry>,
    sources: Vec<Location>,
    open: Mutex<HashMap<u32, Box<dyn ReadSeek + Send>>>,
    questions: Arc<dyn Questions>,
    remembered: RememberedChoices,
    /// The place of the plugin the command was started in.
    place: Option<CommandPlace>,
    forms: CommandForms,
}

impl Callbacks for Asked {
    fn named_password(
        &self,
        params: &PasswordParams,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let refused = |reason| Err(ErrorReply::new(ErrorCode::Unsupported, reason));
        if params.of.is_none() {
            return refused("\"field\" is only for requests about places");
        }
        match &self.place {
            Some(place) => place.password(
                params.field.as_deref(),
                params.prompt.as_deref(),
                params.wrong,
                &*self.questions,
                cancel,
            ),
            None => refused("the command was not started in a place of this plugin"),
        }
    }

    fn form(&self, form: &FormRequest, cancel: &CancelToken) -> Result<FormReply, ErrorReply> {
        self.forms.show(form, &*self.questions, cancel)
    }

    fn password(
        &self,
        params: &PasswordParams,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let question = PasswordQuestion {
            plugin: self.plugin_name.clone(),
            place: self.title.clone(),
            key: params.key.clone(),
            prompt: params.prompt.clone(),
            wrong: params.wrong,
        };
        self.questions
            .password(&question, cancel)
            .map(|given| given.password)
            .ok_or_else(ErrorReply::cancelled)
    }

    fn ask(&self, params: &AskParams, cancel: &CancelToken) -> Result<String, ErrorReply> {
        let key = (self.plugin.clone(), params.key.clone());
        let offered = |id: &str| params.choices.iter().find(|choice| choice.id == id);
        let known = lock(&self.remembered).get(&key).cloned();
        if let Some(known) = known.filter(|id| offered(id).is_some_and(|choice| choice.remember)) {
            return Ok(known);
        }
        let question = ChoiceQuestion {
            plugin: self.plugin_name.clone(),
            place: self.title.clone(),
            title: params.title.clone(),
            text: params.text.clone(),
            choices: params.choices.clone(),
        };
        let chosen = self.questions.choose(&question, cancel);
        let choice = chosen
            .as_deref()
            .and_then(offered)
            .ok_or_else(ErrorReply::cancelled)?;
        if choice.remember {
            lock(&self.remembered).insert(key, choice.id.clone());
        }
        Ok(choice.id.clone())
    }

    fn read(
        &self,
        source: u32,
        offset: u64,
        buffer: &mut [u8],
        cancel: &CancelToken,
    ) -> io::Result<usize> {
        let location = usize::try_from(source)
            .ok()
            .and_then(|id| id.checked_sub(1))
            .and_then(|index| self.sources.get(index))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such source"))?;
        let mut open = lock(&self.open);
        let file = if let Some(file) = open.remove(&source) {
            open.entry(source).or_insert(file)
        } else {
            let file = self
                .registry
                .resolve(location)
                .open_read_with_cancel(location, cancel)
                .map_err(|error| io::Error::other(error.to_string()))?;
            open.entry(source).or_insert(file)
        };
        file.seek(SeekFrom::Start(offset))?;
        file.read(buffer)
    }
}

/// The progress of a plugin as that of a job; its numbers are its own.
fn job_progress(progress: &Progress) -> JobProgress {
    let fraction = match (progress.done, progress.total) {
        (Some(done), Some(total))
            if done.is_finite() && total.is_finite() && done >= 0.0 && total > 0.0 =>
        {
            Some((done / total).min(1.0))
        }
        _ => None,
    };
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "between 0 and the scale"
    )]
    let done = fraction.map_or(0, |part| (part * PROGRESS_SCALE as f64) as u64);
    JobProgress {
        phase: JobPhase::Command,
        bytes_done: done,
        bytes_total: fraction.map_or(0, |_| PROGRESS_SCALE),
        note: progress
            .message
            .clone()
            .filter(|message| !message.is_empty()),
        ..JobProgress::default()
    }
}

/// The job that runs a command. Its answer is in [`PluginCommandRun::answer`]
/// once it has ended well.
pub struct PluginCommandRun {
    host: Arc<PluginHost>,
    command: PluginCommand,
    context: CommandContext,
    questions: Arc<dyn Questions>,
    remembered: RememberedChoices,
    places: Option<PluginFileSystems>,
    answers: Arc<AnswerMemory>,
    answer: Arc<Mutex<Option<CommandAnswer>>>,
}

impl PluginCommandRun {
    #[must_use]
    pub fn new(
        host: Arc<PluginHost>,
        command: PluginCommand,
        context: CommandContext,
        questions: Arc<dyn Questions>,
        remembered: RememberedChoices,
    ) -> Self {
        Self {
            host,
            command,
            context,
            questions,
            remembered,
            places: None,
            answers: Arc::default(),
            answer: Arc::default(),
        }
    }

    /// With the places of the plugins: a command started in one of its own plugin gets
    /// the settings of the connection, and may ask for its password.
    #[must_use]
    pub fn with_places(mut self, places: PluginFileSystems) -> Self {
        self.places = Some(places);
        self
    }

    /// With the last answers of forms, which are changed when the user accepts one.
    #[must_use]
    pub fn with_answers(mut self, answers: Arc<AnswerMemory>) -> Self {
        self.answers = answers;
        self
    }

    /// Where the answer of the plugin is put.
    #[must_use]
    pub fn answer(&self) -> Arc<Mutex<Option<CommandAnswer>>> {
        Arc::clone(&self.answer)
    }

    fn request(&self, ctx: &JobCtx) -> Result<CommandAnswer, PluginError> {
        let error = |problem| PluginError {
            plugin: self.command.plugin_name.clone(),
            problem,
            output: String::new(),
        };
        let found = self
            .host
            .found(&self.command.plugin)
            .ok_or_else(|| error(Problem::Unknown))?;
        let manifest = found
            .manifest
            .as_ref()
            .map_err(|problem| error(problem.clone()))?;
        let (mut params, sources) = params(&self.command, &self.context, self.host.language());
        let place = self
            .places
            .as_ref()
            .and_then(|places| places.place_of_command(&manifest.id, &self.context.folder));
        if let (Some(place), Some(folder)) = (&place, &mut params.folder.place) {
            folder.settings = place.settings().cloned();
        }
        let params = serde_json::to_value(params).map_err(|_| error(Problem::TooLong))?;
        let asked = Asked {
            plugin: self.command.plugin.clone(),
            plugin_name: self.command.plugin_name.clone(),
            title: self.command.title.clone(),
            registry: Arc::clone(&ctx.registry),
            sources,
            open: Mutex::default(),
            questions: Arc::clone(&self.questions),
            remembered: Arc::clone(&self.remembered),
            place,
            forms: CommandForms {
                plugin: self.command.plugin.clone(),
                plugin_name: self.command.plugin_name.clone(),
                command: self.command.spec.id.clone(),
                title: self.command.title.clone(),
                memory: Arc::clone(&self.answers),
            },
        };
        ctx.set_progress(job_progress(&Progress::default()));
        let mut call = self.host.open(
            &self.command.plugin,
            command::RUN,
            params,
            Arc::new(asked),
            &ctx.cancel,
        )?;
        while let Some(event) = call.next_event()? {
            match event {
                Event::Progress(progress) => {
                    ctx.set_progress(job_progress(&progress));
                    // The host keeps only the latest meanwhile.
                    thread::sleep(PROGRESS_EVERY);
                }
                Event::Done(value) => {
                    return RunReply::from_value(value)
                        .and_then(|reply| answer(manifest, reply))
                        .map_err(|reason| error(Problem::Protocol(reason.to_owned())));
                }
                Event::Partial(_) | Event::Data(_) | Event::DataEnd => {}
            }
        }
        Ok(CommandAnswer::default())
    }
}

impl Operation for PluginCommandRun {
    fn kind(&self) -> JobKind {
        JobKind::PluginCommand
    }

    /// Nothing is reserved: what the plugin touches is not known, and a command
    /// that waits for it must not hold up other jobs.
    fn locations(&self) -> Option<Vec<Location>> {
        Some(Vec::new())
    }

    fn plan(&mut self, _: &JobCtx) -> Result<Plan, crate::VfsError> {
        Ok(Plan::default())
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        match self.request(ctx) {
            Ok(answer) => {
                *lock(&self.answer) = Some(answer);
                Outcome::Ok
            }
            Err(error) if error.is_cancelled() => Outcome::Cancelled,
            Err(error) => Outcome::Failed(error.to_string().into()),
        }
    }
}

#[cfg(test)]
#[path = "plugin_command_tests.rs"]
mod tests;
