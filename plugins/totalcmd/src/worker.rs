//! One thread for all calls of a Total Commander plugin, which is not made to be
//! called from several, and the turns requests take on it.
//!
//! A request gets a [`Turn`] and runs jobs on the thread with it, one after the
//! other. While it waits for a job it watches for a cancel, passes questions of
//! the plugin on and tells lcmd that the work goes on.
//!
//! lcmd may read two files of an archive side by side, a bit of each. A request that
//! waits for lcmd to take its data ([`Turn::pause`]) therefore gives its turn to one
//! that has waited for [`GRACE`], or both would wait for ever; it starts anew later.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lcmd_plugin::{ErrorCode, ErrorReply, Progress, Request};

use crate::native::wcx::Asked;

/// How often a waiting request looks around.
const TICK: Duration = Duration::from_millis(50);
/// How often lcmd is told that the work goes on; it gives up after 30 seconds of
/// silence.
const SIGN_OF_LIFE: Duration = Duration::from_secs(1);
/// How long a request waits before it takes the turn of a paused one.
const GRACE: Duration = Duration::from_millis(250);

/// What the thread works with: it stays there from its making on.
pub trait State: 'static {
    /// Ends what a request has begun: its turn is over.
    fn reset(&mut self);

    /// The program ends.
    fn end(&mut self) {
        self.reset();
    }
}

type Job<S> = Box<dyn FnOnce(&mut S) + Send>;

pub struct Worker<S> {
    jobs: Mutex<Sender<Job<S>>>,
    signals: Arc<Signals>,
    turns: Mutex<Turns>,
    news: Condvar,
    /// How long a call may take without a sign of life from the plugin.
    patience: Duration,
}

#[derive(Default)]
struct Turns {
    /// Whose turn it is.
    holder: Option<u64>,
    /// The holder waits for lcmd.
    paused: bool,
    /// The first of the queue is ending what the holder has begun.
    ending: bool,
    queue: VecDeque<u64>,
    last: u64,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the running job and the request that waits for it tell each other.
#[derive(Default)]
pub struct Signals {
    cancel: AtomicBool,
    /// Counts signs of life.
    activity: AtomicU64,
    waiting: Mutex<Option<Sender<News>>>,
    /// How many bytes this turn has to pack, and how many of them are done.
    size: AtomicU64,
    done: AtomicU64,
    stop: OnceLock<Box<dyn Fn() + Send + Sync>>,
    findings: Mutex<Findings>,
}

/// What came up and explains a failure: in the last call of the plugin, except where
/// it says otherwise.
#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools)] // independent of each other
pub struct Findings {
    /// The plugin may ask for the password now.
    pub may_ask: bool,
    /// It did although it may not.
    pub asked_wrongly: bool,
    /// It got the password.
    pub given_now: bool,
    /// It got the password during this turn.
    pub given: bool,
    /// lcmd's answer when there is no password, or that the plugin has refused it;
    /// during this turn.
    pub no_password: Option<ErrorReply>,
    pub volume_missing: bool,
    /// The file it writes is longer than it said.
    pub too_long: bool,
    /// The kinds of questions for the password.
    asked: [bool; 2],
}

enum News {
    Finished,
    /// Something the plugin asks the user, which goes through the request.
    Question(Box<dyn FnOnce(&Request) + Send>),
}

impl Signals {
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// `stop` tells the plugin to end what it does. It is called again and again, on
    /// another thread than the plugin's, while a cancelled job goes on.
    pub fn stop_with(&self, stop: impl Fn() + Send + Sync + 'static) {
        // There is only one plugin.
        let _ = self.stop.set(Box::new(stop));
    }

    fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(stop) = self.stop.get() {
            stop();
        }
    }

    /// From now on lcmd is told how much of `size` bytes is done.
    fn count_to(&self, size: u64) {
        self.done.store(0, Ordering::Relaxed);
        self.size.store(size, Ordering::Relaxed);
    }

    /// A plugin counts the bytes it has done since the last time or, with negative
    /// numbers, tells the part of the whole in percent. Those below -1000 are about one file.
    fn count(&self, size: i32) {
        let whole = self.size.load(Ordering::Relaxed);
        if let Ok(more) = u64::try_from(size) {
            self.done.fetch_add(more, Ordering::Relaxed);
        } else if (-100..0).contains(&size) {
            let done = u128::from(whole) * u128::from(size.unsigned_abs()) / 100;
            let done = u64::try_from(done).unwrap_or(whole);
            self.done.store(done, Ordering::Relaxed);
        }
    }

    fn progress_now(&self) -> Progress {
        let whole = self.size.load(Ordering::Relaxed);
        if whole == 0 {
            return Progress::default();
        }
        // Plugins also count what was in the archive before.
        let done = self.done.load(Ordering::Relaxed).min(whole);
        #[allow(clippy::cast_precision_loss)] // a bar
        Progress {
            done: Some(done as f64),
            total: Some(whole as f64),
            message: None,
        }
    }

    /// A sign of life of the plugin.
    pub fn live(&self) {
        self.activity.fetch_add(1, Ordering::Relaxed);
    }

    /// Before each call of the plugin.
    pub fn begin_call(&self, may_ask: bool) {
        self.live();
        let mut findings = lock(&self.findings);
        *findings = Findings {
            may_ask,
            given: findings.given,
            no_password: findings.no_password.take(),
            ..Findings::default()
        };
    }

    pub fn findings(&self) -> Findings {
        lock(&self.findings).clone()
    }

    /// Asks with the request that waits for the running job; `None` when there is none.
    pub fn ask<T: Send + 'static>(
        &self,
        question: impl FnOnce(&Request) -> T + Send + 'static,
    ) -> Option<T> {
        let waiting = lock(&self.waiting).clone()?;
        let (sender, answer) = mpsc::channel();
        let question = move |request: &Request| {
            // The plugin waits for it.
            let _ = sender.send(question(request));
        };
        waiting.send(News::Question(Box::new(question))).ok()?;
        let answer = answer.recv().ok();
        // The time the user took is not the plugin's.
        self.live();
        answer
    }
}

impl Asked for Signals {
    fn progress(&self, size: i32) -> bool {
        self.live();
        self.count(size);
        !self.is_cancelled()
    }

    fn password(&self, quietly: bool) -> Option<String> {
        let mut findings = lock(&self.findings);
        if !findings.may_ask {
            findings.asked_wrongly = true;
            return None;
        }
        if std::mem::replace(&mut findings.asked[usize::from(quietly)], true) {
            // It has the password and asks again: it was the wrong one. lcmd asks the
            // user and sends the request again.
            findings.no_password.get_or_insert_with(|| {
                ErrorReply::new(ErrorCode::WrongPassword, "The password is wrong.")
            });
            return None;
        }
        drop(findings);
        let password = self.ask(|request| request.password(None, false))?;
        let mut findings = lock(&self.findings);
        let password = password
            .map_err(|reply| findings.no_password = Some(reply))
            .ok()?;
        findings.given = true;
        findings.given_now = true;
        Some(password)
    }

    fn volume_missing(&self) {
        lock(&self.findings).volume_missing = true;
    }
}

impl<S: State> Worker<S> {
    /// Starts the thread. `make` runs on it, before the first job.
    pub fn start(
        patience: Duration,
        make: impl FnOnce(&Arc<Signals>) -> S + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::start_with(Arc::default(), patience, make)
    }

    /// The same with signals somebody else has as well.
    pub fn start_with(
        signals: Arc<Signals>,
        patience: Duration,
        make: impl FnOnce(&Arc<Signals>) -> S + Send + 'static,
    ) -> std::io::Result<Self> {
        let (jobs, todo) = mpsc::channel::<Job<S>>();
        let own = Arc::clone(&signals);
        thread::Builder::new()
            .name("plugin".into())
            .spawn(move || {
                let Ok(first) = todo.recv() else { return };
                let mut state = make(&own);
                first(&mut state);
                for job in todo {
                    job(&mut state);
                }
            })?;
        Ok(Self {
            jobs: Mutex::new(jobs),
            signals,
            turns: Mutex::default(),
            news: Condvar::new(),
            patience,
        })
    }

    fn turns(&self) -> MutexGuard<'_, Turns> {
        lock(&self.turns)
    }

    fn wait<'a>(&self, turns: MutexGuard<'a, Turns>) -> MutexGuard<'a, Turns> {
        self.news
            .wait_timeout(turns, TICK)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    /// Waits until it is this request's turn.
    pub fn turn<'a>(&'a self, request: &'a Request) -> Result<Turn<'a, S>, ErrorReply> {
        let begin = Instant::now();
        let mut pulse = Pulse::new(self, request);
        let mut turns = self.turns();
        turns.last += 1;
        let ticket = turns.last;
        turns.queue.push_back(ticket);
        loop {
            if request.is_cancelled() {
                turns.queue.retain(|other| *other != ticket);
                self.news.notify_all();
                return Err(ErrorReply::cancelled());
            }
            if turns.queue.front() == Some(&ticket) {
                let free = turns.holder.is_none();
                if free || (turns.paused && begin.elapsed() >= GRACE) {
                    turns.ending = !free;
                    break;
                }
            }
            turns = self.wait(turns);
            pulse.tick();
        }
        drop(turns);
        let turn = Turn {
            worker: self,
            request,
            ticket,
        };
        *lock(&self.signals.findings) = Findings::default();
        self.signals.count_to(0);
        // Usually there is nothing to end.
        let ended = turn.run(None, State::reset);
        let mut turns = self.turns();
        turns.queue.pop_front();
        turns.holder = Some(ticket);
        turns.paused = false;
        turns.ending = false;
        drop(turns);
        self.news.notify_all();
        ended.map(|()| turn)
    }

    /// Stops what the thread does, if the plugin lets it, so that the plugin can close
    /// its files; waits at most `limit`.
    pub fn stop(&self, limit: Duration) {
        self.signals.cancel();
        let (done, stopped) = mpsc::channel();
        let job: Job<S> = Box::new(move |state| {
            state.end();
            // Nobody waits any more after the limit.
            let _ = done.send(());
        });
        if lock(&self.jobs).send(job).is_ok() {
            let begin = Instant::now();
            while begin.elapsed() < limit
                && stopped.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout)
            {
                self.signals.cancel();
            }
        }
    }
}

/// The right to use the thread, until it is dropped.
pub struct Turn<'a, S: State> {
    worker: &'a Worker<S>,
    request: &'a Request,
    ticket: u64,
}

impl<S: State> Turn<'_, S> {
    /// Runs `job` on the thread and waits for it, also when the request is cancelled:
    /// the plugin learns that through its callback. When it does not react, lcmd ends
    /// the process. `growing`: a file the job writes, and how long it may become.
    pub fn run<T: Send + 'static>(
        &self,
        growing: Option<(&Path, u64)>,
        job: impl FnOnce(&mut S) -> T + Send + 'static,
    ) -> Result<T, ErrorReply> {
        let bug = || ErrorReply::new(ErrorCode::Internal, "The adapter has failed.");
        let signals = &self.worker.signals;
        signals
            .cancel
            .store(self.request.is_cancelled(), Ordering::Relaxed);
        let (sender, news) = mpsc::channel();
        *lock(&signals.waiting) = Some(sender.clone());
        let (give, result) = mpsc::channel();
        let job: Job<S> = Box::new(move |state| {
            // The message of a panic is on standard error. Both ends may be gone.
            if let Ok(value) = catch_unwind(AssertUnwindSafe(|| job(state))) {
                let _ = give.send(value);
            }
            let _ = sender.send(News::Finished);
        });
        lock(&self.worker.jobs).send(job).map_err(|_| bug())?;
        self.wait_for(&news, growing);
        *lock(&signals.waiting) = None;
        signals.live();
        self.request.check_cancelled()?;
        result.try_recv().map_err(|_| bug())
    }

    /// Until the job is finished.
    fn wait_for(&self, news: &Receiver<News>, growing: Option<(&Path, u64)>) {
        let signals = &self.worker.signals;
        let mut pulse = Pulse::new(self.worker, self.request);
        loop {
            match news.recv_timeout(TICK) {
                Ok(News::Question(ask)) => ask(self.request),
                Ok(News::Finished) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.request.is_cancelled() {
                signals.cancel();
            }
            if let Some((path, limit)) = growing
                && std::fs::symlink_metadata(path).is_ok_and(|file| file.len() > limit)
            {
                lock(&signals.findings).too_long = true;
                signals.cancel.store(true, Ordering::Relaxed);
            }
            pulse.tick();
        }
    }

    /// The next jobs work on `size` bytes, of which lcmd is told how many are done.
    pub fn count_to(&self, size: u64) {
        self.worker.signals.count_to(size);
    }

    /// From now on another request may take the turn: this one does nothing on the
    /// thread until [`Turn::resume`].
    pub fn pause(&self) {
        self.worker.turns().paused = true;
        self.worker.news.notify_all();
    }

    /// Whether it is still this request's turn. If not, drop it and ask for another.
    pub fn resume(&self) -> bool {
        let mut turns = self.worker.turns();
        while turns.ending {
            turns = self.worker.wait(turns);
        }
        let own = turns.holder == Some(self.ticket);
        if own {
            turns.paused = false;
        }
        own
    }
}

impl<S: State> Drop for Turn<'_, S> {
    /// The archive is closed when lcmd gets the answer.
    fn drop(&mut self) {
        if self.resume() {
            // Fails when the request is cancelled, but only after the job.
            let _ = self.run(None, State::reset);
            self.worker.turns().holder = None;
            self.worker.news.notify_all();
        }
    }
}

/// Tells lcmd that a request is still worked on, as long as the plugin shows signs of
/// life, and for a while after the last one: opening a large archive can take long
/// without any. Then lcmd is left to give up.
struct Pulse<'a> {
    signals: &'a Signals,
    request: &'a Request,
    patience: Duration,
    seen: u64,
    changed: Instant,
    told: Instant,
}

impl<'a> Pulse<'a> {
    fn new<S>(worker: &'a Worker<S>, request: &'a Request) -> Self {
        Self {
            signals: &worker.signals,
            request,
            patience: worker.patience,
            seen: worker.signals.activity.load(Ordering::Relaxed),
            changed: Instant::now(),
            told: Instant::now(),
        }
    }

    fn tick(&mut self) {
        if self.told.elapsed() < SIGN_OF_LIFE {
            return;
        }
        let seen = self.signals.activity.load(Ordering::Relaxed);
        let is_live = seen != self.seen;
        if is_live {
            self.seen = seen;
            self.changed = Instant::now();
        }
        if is_live || self.changed.elapsed() < self.patience {
            self.told = Instant::now();
            // Fails when the request is cancelled, which is noticed elsewhere.
            let _ = self.request.progress(self.signals.progress_now());
        }
    }
}
