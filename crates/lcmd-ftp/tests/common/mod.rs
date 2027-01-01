//! What the tests of the FTP client share: a scripted server ([`fake`]),
//! throwaway certificates and an answering user.

#![allow(dead_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::struct_excessive_bools
)]

pub mod certificate;
pub mod fake;
#[cfg(unix)]
pub mod real;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::network::Secret;
use lcmd_core::{BasicPlatform, CancelToken, Location, Vfs, VfsRegistry, WriteOpts};
use lcmd_ftp::{Answer, ConnectError, Connected, FtpVfs, Login, Options, Prompt, Prompter};

/// Gives prepared answers and keeps the questions.
#[derive(Default)]
pub struct Scripted {
    answers: Mutex<VecDeque<Answer>>,
    pub asked: Mutex<Vec<Prompt>>,
}

impl Scripted {
    pub fn new(answers: Vec<Answer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            asked: Mutex::default(),
        })
    }

    pub fn questions(&self) -> Vec<Prompt> {
        self.asked.lock().unwrap().clone()
    }
}

impl Prompter for Scripted {
    fn ask(&self, prompt: Prompt) -> Answer {
        self.asked.lock().unwrap().push(prompt);
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Answer::Cancel)
    }
}

/// Short limits: a test that waits for one takes a second.
pub fn options() -> Options {
    Options {
        connect_timeout: Duration::from_secs(60),
        reply_timeout: Duration::from_secs(60),
        data_timeout: Duration::from_secs(60),
        ..Options::default()
    }
}

pub fn login(user: &str, password: &str) -> Login {
    Login {
        user: Some(user.to_owned()),
        password: Some(Secret::new(password)),
        ..Login::default()
    }
}

pub fn connect(
    vfs: &FtpVfs,
    uri: &str,
    login: Login,
    prompter: &Arc<Scripted>,
) -> Result<Connected, ConnectError> {
    vfs.connect(uri, login, prompter.clone(), &CancelToken::default())
}

pub fn remote(uri: impl Into<String>) -> Location {
    Location::Remote { uri: uri.into() }
}

pub fn names(vfs: &FtpVfs, folder: &Location) -> Vec<String> {
    let mut names = Vec::new();
    vfs.read_dir(folder, &CancelToken::default(), &mut |batch| {
        names.extend(
            batch
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })
    .unwrap();
    names.sort();
    names
}

pub fn read(vfs: &FtpVfs, file: &Location) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut vfs.open_read(file).unwrap(), &mut data)?;
    Ok(data)
}

pub fn write(vfs: &FtpVfs, file: &Location, data: &[u8]) -> std::io::Result<()> {
    let mut writer = vfs.open_write(file, WriteOpts).unwrap();
    writer.write_all(data)?;
    writer.flush()
}

/// Bytes with no short period.
pub fn pattern(length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| (index % 251 + index / 251 % 7) as u8)
        .collect()
}

pub fn registry(vfs: &FtpVfs) -> Arc<VfsRegistry> {
    let registry = Arc::new(VfsRegistry::default());
    for scheme in FtpVfs::schemes() {
        registry.register_scheme(scheme, Arc::new(vfs.clone()));
    }
    registry
}

pub fn run_job(registry: &Arc<VfsRegistry>, operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events
            .recv_timeout(Duration::from_secs(60))
            .expect("job events")
        {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            JobEvent::Question { reply, .. } => panic!("unexpected question {reply:?}"),
            _ => {}
        }
    }
}

/// A temporary local folder.
pub struct TempFolder(pub std::path::PathBuf);

impl TempFolder {
    pub fn new(name: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("lcmd-ftp-{name}-{}-{id}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
