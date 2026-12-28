//! What a file system plugin (WFX) asks and tells while it works, and what becomes of it.
//!
//! lcmd asks the user only while it connects (`filesystem.connect`). A question that comes
//! up in another request makes that request fail; lcmd then offers to connect, and the
//! question is asked there: by listing the same folder again, which usually makes the
//! plugin ask again, or directly. The answer is kept for the request that follows.
//! Passwords are not kept here: lcmd has them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lcmd_plugin::{AskChoice, ErrorCode, ErrorReply};

use crate::native::wfx::{Asked, Kind, LogKind, Question};
use crate::text::hash;
use crate::worker::Signals;

/// The most questions during one operation: a plugin may never be content.
const MAX_QUESTIONS: usize = 20;
/// The most answers and connections that are remembered.
const MAX_REMEMBERED: usize = 200;
/// The longest key lcmd takes, in bytes.
const MAX_KEY: usize = 200;
/// The longest text of a plugin that is shown, in characters.
const MAX_TEXT: usize = 1000;

pub struct Talk {
    signals: Arc<Signals>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The folder of the running operation, as the plugin knows it.
    folder: String,
    is_listing: bool,
    /// The user can be asked now.
    is_connecting: bool,
    /// The plugin tidies up after a cancel.
    ignores_cancel: bool,
    /// How many questions came during this operation.
    questions: usize,
    /// Why the plugin got no answer.
    refused: Option<ErrorReply>,
    /// What the plugin has said about its failure.
    message: Option<String>,
    /// The passwords given during this operation, by key, so that none is repeated in a
    /// message and a second question for one is known to mean that it was wrong.
    given: Vec<(String, String)>,
    /// How many of them there were when the plugin told of a connection.
    connected_with: Option<usize>,
    /// The keys of passwords that did not lead to a folder.
    suspects: HashSet<String>,
    answers: HashMap<String, Answer>,
    /// The keys of questions with the answer no during this operation.
    declined: Vec<String>,
    /// Keys of what was asked since connecting began.
    asked: HashSet<String>,
    pending: Option<Pending>,
    /// Open connections, as `FsDisconnect` wants them.
    roots: Vec<String>,
}

struct Answer {
    /// `None` for no.
    text: Option<String>,
    /// For every time; otherwise only for the next.
    stays: bool,
}

/// A question that has to wait until lcmd connects.
#[derive(Clone)]
pub struct Pending {
    pub folder: String,
    question: Question,
    is_listing: bool,
}

/// `text` without control characters, at most `limit` characters.
fn clean(text: &str, limit: usize) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(limit)
        .collect();
    text.trim().to_owned()
}

/// What lcmd knows a question by. Each connection of a plugin, a folder in its root, has
/// passwords of its own.
fn key(folder: &str, question: &Question) -> String {
    let connection = folder.split('\\').nth(1).unwrap_or_default();
    let Question {
        kind,
        title,
        text,
        suggested,
    } = question;
    let full = format!("{connection}\\{kind:?}\\{title}\\{text}\\{suggested}");
    // Long ones differ by the number.
    let mut key = format!("{:08x} {}", hash(&full), clean(&full, MAX_KEY));
    while key.len() > MAX_KEY {
        key.pop();
    }
    key
}

impl Talk {
    pub fn new(signals: Arc<Signals>) -> Self {
        Self {
            signals,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Before the calls of an operation in `folder`.
    pub fn begin(&self, folder: &str, is_listing: bool) {
        self.signals.begin_call(false);
        let mut state = self.state();
        folder.clone_into(&mut state.folder);
        state.is_listing = is_listing;
        state.ignores_cancel = false;
        state.questions = 0;
        state.refused = None;
        state.message = None;
        state.given.clear();
        state.connected_with = None;
        state.declined.clear();
    }

    /// After them, when they have led to something: no password is suspected any more.
    pub fn succeeded(&self) {
        let mut state = self.state();
        state.given.clear();
        state.suspects.clear();
    }

    /// From now on the plugin is not told to stop.
    pub fn tidy_up(&self) {
        self.state().ignores_cancel = true;
    }

    /// Why the plugin got no answer, if that was so.
    pub fn refused(&self) -> Option<ErrorReply> {
        self.state().refused.clone()
    }

    /// The operation has failed. Whether the user has said no to a question of it; that answer
    /// is forgotten, so that the user can change their mind.
    pub fn declined(&self) -> bool {
        let mut state = self.state();
        let keys = std::mem::take(&mut state.declined);
        for key in &keys {
            state.answers.remove(key);
        }
        !keys.is_empty()
    }

    /// What the plugin has said, without passwords.
    pub fn message(&self) -> Option<String> {
        let state = self.state();
        let mut message = state.message.clone()?;
        for (_, password) in &state.given {
            if !password.is_empty() {
                message = message.replace(password, "***");
            }
        }
        Some(clean(&message, MAX_TEXT)).filter(|message| !message.is_empty())
    }

    /// The folder could not be opened. Whether that may be due to a password given for it: the
    /// interface has no way to say that it was wrong. The user is asked again then. `is_missing`:
    /// the system says that the folder does not exist. Some plugins leave that error when they
    /// were not let in, but then they have said something.
    pub fn suspect_passwords(&self, is_missing: bool) -> bool {
        let mut state = self.state();
        if state.connected_with == Some(state.given.len()) || is_missing && state.message.is_none()
        {
            return false;
        }
        let keys: Vec<String> = state.given.iter().map(|(key, _)| key.clone()).collect();
        let is_any = !keys.is_empty();
        if state.suspects.len() < MAX_REMEMBERED {
            state.suspects.extend(keys);
        }
        is_any
    }

    /// The user can be asked until [`Talk::connected`]. What has waited for that.
    pub fn connect(&self) -> Option<Pending> {
        let mut state = self.state();
        state.is_connecting = true;
        state.asked.clear();
        state.pending.take()
    }

    pub fn connected(&self) {
        self.state().is_connecting = false;
    }

    /// Asks what has waited, unless the plugin has asked it again since then. Runs on the
    /// thread of the plugin.
    pub fn ask_pending(&self, pending: Pending) -> Result<(), ErrorReply> {
        let key = key(&pending.folder, &pending.question);
        if self.state().asked.contains(&key) {
            return Ok(());
        }
        self.begin(&pending.folder, pending.is_listing);
        self.question(pending.question);
        self.refused().map_or(Ok(()), Err)
    }

    /// The connections the plugin has told of, each once.
    pub fn take_roots(&self) -> Vec<String> {
        std::mem::take(&mut self.state().roots)
    }

    fn refuse(&self, question: Question, reply: ErrorReply) {
        let mut state = self.state();
        let needs_user = matches!(
            reply.code,
            ErrorCode::PasswordRequired | ErrorCode::WrongPassword | ErrorCode::QuestionRequired
        );
        if needs_user {
            state.pending = Some(Pending {
                folder: state.folder.clone(),
                question,
                is_listing: state.is_listing,
            });
        }
        state.refused = Some(reply);
    }

    fn password(&self, question: Question, key: String) -> Option<String> {
        let is_wrong = {
            let mut state = self.state();
            state.suspects.remove(&key) || state.given.iter().any(|(given, _)| *given == key)
        };
        let prompt = [&question.text, &question.title]
            .map(|text| clean(text, 300))
            .into_iter()
            .find(|text| !text.is_empty());
        let own = key.clone();
        let answer = self
            .signals
            .ask(move |request| request.password_for(Some(&own), prompt.as_deref(), is_wrong))?;
        match answer {
            Ok(password) => {
                self.state().given.push((key, password.clone()));
                Some(password)
            }
            Err(reply) => {
                self.refuse(question, reply);
                None
            }
        }
    }

    /// `labels`: those of yes and, where the question has a no of its own, of no. Without
    /// one, the Cancel button of lcmd is the no: two of them would be one too many.
    fn choose(&self, question: Question, key: String, labels: &[&str]) -> Option<String> {
        {
            let mut state = self.state();
            if !state.is_connecting
                && let Some(answer) = state.answers.get(&key)
            {
                let (text, stays) = (answer.text.clone(), answer.stays);
                if !stays {
                    state.answers.remove(&key);
                }
                if text.is_none() {
                    state.declined.push(key);
                }
                return text;
            }
        }
        let choices: Vec<AskChoice> = ["yes", "no"]
            .into_iter()
            .zip(labels)
            .map(|(id, label)| AskChoice {
                id: id.to_owned(),
                label: clean(label, 100),
                remember: false,
            })
            .collect();
        let is_cancel_no = choices.len() == 1;
        let (own, title, text) = (key.clone(), title(&question), clean(&question.text, 1000));
        let answer = self
            .signals
            .ask(move |request| request.choose(&own, &title, &text, &choices))?;
        let answer = match answer {
            // The dialog was closed, not the whole operation.
            Err(reply)
                if is_cancel_no
                    && reply.code == ErrorCode::Cancelled
                    && !self.signals.is_cancelled() =>
            {
                Ok("no".to_owned())
            }
            answer => answer,
        };
        match answer {
            Ok(choice) => {
                let text = (choice == "yes").then(|| question.suggested.clone());
                let mut state = self.state();
                if text.is_none() {
                    state.declined.push(key.clone());
                }
                if state.answers.len() < MAX_REMEMBERED {
                    let answer = Answer {
                        text: text.clone(),
                        stays: state.is_listing,
                    };
                    state.answers.insert(key, answer);
                }
                text
            }
            Err(reply) => {
                self.refuse(question, reply);
                None
            }
        }
    }

    /// Shows a message, when that is possible. Elsewhere it becomes the text of the error.
    fn show(&self, question: &Question, key: String) {
        let text = clean(&question.text, MAX_TEXT);
        self.state().message = Some(text.clone());
        if !self.state().is_connecting {
            return;
        }
        let title = title(question);
        let choices = [AskChoice {
            id: "ok".to_owned(),
            label: "OK".to_owned(),
            remember: false,
        }];
        // Closing the dialog is no answer to anything.
        let _ = self
            .signals
            .ask(move |request| request.choose(&key, &title, &text, &choices));
    }
}

/// The title of a dialog, which lcmd wants to have one.
fn title(question: &Question) -> String {
    let title = clean(&question.title, 200);
    let kind = match question.kind {
        Kind::Text(what) => what,
        Kind::Password => "Password",
        Kind::Message => "Message",
        Kind::YesNo | Kind::OkCancel => "Question",
    };
    if title.is_empty() {
        kind.to_owned()
    } else {
        title
    }
}

impl Asked for Talk {
    fn progress(&self) -> bool {
        self.signals.live();
        !self.signals.is_cancelled() || self.state().ignores_cancel
    }

    fn log(&self, kind: LogKind, text: &str) {
        self.signals.live();
        let mut state = self.state();
        match kind {
            LogKind::Error => state.message = Some(text.to_owned()),
            LogKind::Connected => {
                state.connected_with = Some(state.given.len());
                let root = text.strip_prefix("CONNECT").map(str::trim);
                if let Some(root) = root.filter(|root| root.starts_with('\\'))
                    && state.roots.len() < MAX_REMEMBERED
                    && !state.roots.iter().any(|known| known == root)
                {
                    state.roots.push(root.to_owned());
                }
            }
            LogKind::Disconnected => {
                state
                    .roots
                    .retain(|root| !text.split_whitespace().any(|word| word == root));
            }
        }
    }

    fn question(&self, question: Question) -> Option<String> {
        self.signals.live();
        let key = {
            let mut state = self.state();
            state.questions += 1;
            // What it said before it asked is not why it fails later.
            state.message = None;
            if state.questions > MAX_QUESTIONS {
                let text = "The plugin asks too many questions.";
                state.refused = Some(ErrorReply::new(ErrorCode::Internal, text));
                return None;
            }
            let key = key(&state.folder, &question);
            if state.asked.len() < MAX_REMEMBERED {
                state.asked.insert(key.clone());
            }
            key
        };
        match question.kind {
            Kind::Password => self.password(question, key),
            Kind::Message => {
                self.show(&question, key);
                Some(String::new())
            }
            Kind::YesNo => self.choose(question, key, &["Yes", "No"]),
            Kind::OkCancel => self.choose(question, key, &["OK"]),
            Kind::Text(what) if question.suggested.trim().is_empty() => {
                let asks = [&question.text, &question.title]
                    .map(|text| clean(text, 300))
                    .into_iter()
                    .find(|text| !text.is_empty());
                let text = format!(
                    "The plugin wants a text to be typed in ({}), which lcmd cannot ask for. \
                     Many plugins can have it in their settings file instead.",
                    asks.as_deref().unwrap_or(what)
                );
                self.refuse(question, ErrorReply::new(ErrorCode::Unsupported, text));
                None
            }
            Kind::Text(_) => {
                let label = format!("Use “{}”", clean(&question.suggested, 80));
                self.choose(question, key, &[&label])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(kind: Kind, text: &str) -> Question {
        Question {
            kind,
            title: String::new(),
            text: text.into(),
            suggested: String::new(),
        }
    }

    #[test]
    fn keys_fit_and_differ() {
        let long = "ż".repeat(4000);
        let mut keys = HashSet::new();
        for folder in ["\\", "\\one", "\\two"] {
            for text in ["", "a", "a\nb", "a b", &long, &format!("{long}x")] {
                for kind in [Kind::Password, Kind::YesNo] {
                    let key = key(folder, &question(kind, text));
                    assert!((1..=MAX_KEY).contains(&key.len()));
                    assert!(keys.insert(key), "{folder} {text}");
                }
            }
        }
        let ask = question(Kind::Password, "Password:");
        assert_eq!(key("\\one\\a", &ask), key("\\one\\b\\c", &ask));
    }

    #[test]
    fn what_the_plugin_says_is_limited_and_has_no_password() {
        let talk = Talk::new(Arc::default());
        talk.begin("\\", false);
        assert_eq!(talk.message(), None);
        talk.state()
            .given
            .extend([("a".into(), "secret".into()), ("b".into(), String::new())]);
        talk.log(LogKind::Error, "login me:secret\r\nfailed");
        assert_eq!(talk.message().unwrap(), "login me:***  failed");
        talk.log(LogKind::Error, &"x".repeat(100_000));
        assert_eq!(talk.message().unwrap().len(), MAX_TEXT);
        talk.log(LogKind::Error, "\n");
        assert_eq!(talk.message(), None);
    }

    #[test]
    fn connections_are_remembered_until_they_end() {
        let talk = Talk::new(Arc::default());
        for text in [
            "CONNECT \\a",
            "CONNECT \\a",
            "CONNECT \\b c",
            "hello",
            "CONNECT x",
        ] {
            talk.log(LogKind::Connected, text);
        }
        talk.log(LogKind::Disconnected, "DISCONNECT \\a");
        assert_eq!(talk.take_roots(), ["\\b c"]);
        for number in 0..1000 {
            talk.log(LogKind::Connected, &format!("CONNECT \\{number}"));
        }
        assert_eq!(talk.take_roots().len(), MAX_REMEMBERED);
    }

    #[test]
    fn a_password_is_suspected_only_where_it_may_be_wrong() {
        let talk = Talk::new(Arc::default());
        let give = || {
            talk.begin("\\", true);
            assert!(!talk.suspect_passwords(false), "there is none");
            talk.state().given.push(("a".into(), "x".into()));
        };
        give();
        assert!(talk.suspect_passwords(false));
        // It seems that the folder does not exist, and nothing speaks against that.
        assert!(!talk.suspect_passwords(true));
        talk.log(LogKind::Error, "Login failed");
        assert!(talk.suspect_passwords(true));
        // The plugin was let in.
        give();
        talk.log(LogKind::Connected, "CONNECT \\a");
        talk.log(LogKind::Error, "No such folder");
        assert!(!talk.suspect_passwords(true) && !talk.suspect_passwords(false));
        // Another password for something else.
        talk.state().given.push(("b".into(), "y".into()));
        assert!(talk.suspect_passwords(false));
    }

    #[test]
    fn questions_come_to_an_end() {
        let talk = Talk::new(Arc::default());
        talk.begin("\\", true);
        for _ in 0..MAX_QUESTIONS {
            assert!(talk.question(question(Kind::Message, "x")).is_some());
        }
        assert!(talk.question(question(Kind::Message, "x")).is_none());
        assert!(talk.refused().unwrap().message.contains("too many"));
        // Nor is there a text to type.
        talk.begin("\\", true);
        assert!(
            talk.question(question(Kind::Text("Name"), "Who?"))
                .is_none()
        );
        let refused = talk.refused().unwrap();
        assert_eq!(refused.code, ErrorCode::Unsupported);
        assert!(refused.message.contains("Who?"));
    }
}
