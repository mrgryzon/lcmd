//! The SSH agent: a Unix socket (`SSH_AUTH_SOCK`) on Linux; on Windows the
//! OpenSSH agent's named pipe, else Pageant.

use std::time::Duration;

use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::agent::{AgentIdentity, Constraint};
use russh::keys::{HashAlg, PrivateKey, PublicKey};

use crate::settings::AgentSource;

pub(crate) type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

/// How long an agent may take to answer before it is treated as absent.
const AGENT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long an agent may take to sign: it may ask the user to confirm the use of the
/// key, or to touch a security key. Less than the two minutes an OpenSSH server
/// gives a login by default, so that other ways to log in can still be tried.
const SIGN_TIMEOUT: Duration = Duration::from_secs(90);

/// The agent as the signer of a login: one that does not answer is given up.
pub(crate) struct Signing<'a> {
    agent: &'a mut Agent,
    limit: Duration,
    /// It did not answer: what it says from now on may belong to the question
    /// that was given up.
    pub(crate) gave_up: bool,
}

impl<'a> Signing<'a> {
    pub(crate) fn new(agent: &'a mut Agent) -> Self {
        Self {
            agent,
            limit: SIGN_TIMEOUT,
            gave_up: false,
        }
    }
}

impl russh::Signer for Signing<'_> {
    type Error = russh::AgentAuthError;

    async fn auth_sign(
        &mut self,
        key: &AgentIdentity,
        hash_alg: Option<HashAlg>,
        to_sign: Vec<u8>,
    ) -> Result<Vec<u8>, Self::Error> {
        let signed = self.agent.auth_sign(key, hash_alg, to_sign);
        if let Ok(signed) = tokio::time::timeout(self.limit, signed).await {
            return signed;
        }
        self.gave_up = true;
        let error = std::io::Error::from(std::io::ErrorKind::TimedOut);
        Err(russh::keys::Error::IO(error).into())
    }
}

/// Connects to the agent of `source` (`None`: none answers). An agent counts
/// only when it answered the question for its keys: opening the way to it
/// says nothing, as for Pageant, which "connects" when it is not there.
pub(crate) async fn connect(source: &AgentSource) -> Option<Agent> {
    let connected = tokio::time::timeout(AGENT_TIMEOUT, async {
        let mut agent = open(source).await?;
        agent.request_identities().await.ok()?;
        Some(agent)
    })
    .await;
    connected.ok().flatten()
}

/// The way to the agent of `source`, whether or not one is at its other end.
async fn open(source: &AgentSource) -> Option<Agent> {
    match source {
        AgentSource::None => None,
        #[cfg(unix)]
        AgentSource::Socket(path) => AgentClient::connect_uds(path)
            .await
            .ok()
            .map(AgentClient::dynamic),
        #[cfg(not(unix))]
        AgentSource::Socket(_) => None,
        #[cfg(windows)]
        AgentSource::Windows { pipe } => match AgentClient::connect_named_pipe(pipe).await {
            Ok(client) => Some(client.dynamic()),
            Err(_) => AgentClient::connect_pageant()
                .await
                .ok()
                .map(AgentClient::dynamic),
        },
        #[cfg(not(windows))]
        AgentSource::Windows { .. } => None,
    }
}

/// The plain public keys the agent holds (certificates are skipped: the
/// built-in client does not offer them).
pub(crate) async fn identities(agent: &mut Agent) -> Vec<PublicKey> {
    match tokio::time::timeout(AGENT_TIMEOUT, agent.request_identities()).await {
        Ok(Ok(identities)) => identities
            .into_iter()
            .filter_map(|identity| match identity {
                AgentIdentity::PublicKey { key, .. } => Some(key),
                AgentIdentity::Certificate { .. } => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether an agent answers at `source`.
pub(crate) async fn running(source: &AgentSource) -> bool {
    connect(source).await.is_some()
}

/// Adds `key` to the agent of `source`, for `lifetime` seconds (`None`: as
/// long as the agent keeps keys), asking before each use when `confirm`.
pub(crate) async fn add(
    source: &AgentSource,
    key: &PrivateKey,
    lifetime: Option<u32>,
    confirm: bool,
) -> Result<(), String> {
    let mut agent = connect(source)
        .await
        .ok_or_else(|| lcmd_core::i18n::gettext("no SSH agent answers"))?;
    let mut constraints = Vec::new();
    if let Some(seconds) = lifetime {
        constraints.push(Constraint::KeyLifetime { seconds });
    }
    if confirm {
        constraints.push(Constraint::Confirm);
    }
    match tokio::time::timeout(AGENT_TIMEOUT, agent.add_identity(key, &constraints)).await {
        Ok(Ok(())) => Ok(()),
        // Windows' OpenSSH agent and Pageant refuse both constraints.
        Ok(Err(_)) if !constraints.is_empty() => Err(lcmd_core::i18n::gettext(
            "the SSH agent does not keep keys for a limited time or ask before each use",
        )),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err(lcmd_core::i18n::gettext("the SSH agent did not answer")),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    use super::*;

    /// An agent's socket that reads a question and answers `answer` to it,
    /// then closes.
    fn socket(dir: &std::path::Path, answer: &'static [u8]) -> AgentSource {
        let path = dir.join(format!("agent-{}", answer.len()));
        let listener = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut question = [0; 5];
                if stream.read_exact(&mut question).is_ok() {
                    let _ = stream.write_all(answer);
                }
            }
        });
        AgentSource::Socket(path)
    }

    /// Takes connections and says nothing.
    #[test]
    fn an_agent_that_does_not_sign_is_given_up() {
        use russh::Signer as _;
        let dir = std::env::temp_dir().join(format!("lcmd-sign-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent");
        let listener = UnixListener::bind(&path).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut blob = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        blob.extend([7; 32]);
        let key = AgentIdentity::PublicKey {
            key: PublicKey::from_bytes(&blob).unwrap(),
            comment: String::new(),
        };
        runtime.block_on(async {
            let mut agent = open(&AgentSource::Socket(path)).await.unwrap();
            let mut signing = Signing::new(&mut agent);
            // There is time to confirm the use of a key.
            assert!(signing.limit >= Duration::from_mins(1));
            signing.limit = Duration::from_millis(100);
            let signed = signing.auth_sign(&key, None, vec![1, 2, 3]);
            let signed = tokio::time::timeout(Duration::from_secs(20), signed)
                .await
                .expect("waited for the agent");
            assert!(signed.is_err() && signing.gave_up);
        });
        drop(listener);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_agent_counts_only_when_it_answers() {
        let dir = std::env::temp_dir().join(format!("lcmd-agent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // As Pageant that is not there: the connection opens, then ends.
        let silent = socket(&dir, b"");
        assert!(!runtime.block_on(running(&silent)));
        // An empty list of keys (SSH_AGENT_IDENTITIES_ANSWER).
        let empty = socket(&dir, &[0, 0, 0, 5, 12, 0, 0, 0, 0]);
        assert!(runtime.block_on(running(&empty)));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
