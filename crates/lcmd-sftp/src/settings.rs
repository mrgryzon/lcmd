//! What a connection uses from the user's SSH setup: the agent, the key
//! files, the `known_hosts` files and whether new host keys are hashed.
//!
//! When the system `ssh` is installed, `ssh -G` gives the effective values
//! of `~/.ssh/config` for the host (`IdentityFile`, `IdentitiesOnly`,
//! `HostName`, `Port`, `User`, `HostKeyAlias`, `UserKnownHostsFile`,
//! `HashKnownHosts`); otherwise OpenSSH's defaults apply. Nothing here is
//! written; the configuration stays OpenSSH's.

use std::path::PathBuf;

use lcmd_core::network::{known_hosts, ssh as core_ssh};

use crate::uri::ConnKey;

/// Where the SSH agent is reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentSource {
    /// No agent.
    None,
    /// A Unix socket (`SSH_AUTH_SOCK`).
    Socket(PathBuf),
    /// Windows: the OpenSSH agent's named pipe, then Pageant.
    Windows { pipe: String },
}

/// The OpenSSH agent's pipe on Windows.
pub const WINDOWS_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

impl AgentSource {
    /// The agent of this session: `SSH_AUTH_SOCK`, or on Windows the
    /// OpenSSH agent pipe and Pageant (`SSH_AUTH_SOCK`, when set there,
    /// names a pipe).
    #[must_use]
    pub fn system() -> Self {
        let socket = core_ssh::own_agent_socket();
        #[cfg(windows)]
        {
            Self::Windows {
                pipe: socket.unwrap_or_else(|| WINDOWS_AGENT_PIPE.to_owned()),
            }
        }
        #[cfg(not(windows))]
        {
            socket.map_or(Self::None, |socket| Self::Socket(PathBuf::from(socket)))
        }
    }
}

/// `path` with the system's separators: Windows' `ssh -G` prints
/// `C:\Users\me/.ssh/known_hosts`, which the host key question shows.
fn tidy(path: &std::path::Path) -> PathBuf {
    path.components().collect()
}

/// The SSH setup of one connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshSettings {
    /// The host to connect to (`HostName`; else the URI's host).
    pub hostname: Option<String>,
    pub port: Option<u16>,
    /// `User`: the user name when the URI and the location name none.
    pub user: Option<String>,
    /// `HostKeyAlias`: the name of the server's keys in `known_hosts`.
    pub host_key_alias: Option<String>,
    /// `IdentityFile`s, in order.
    pub identity_files: Vec<PathBuf>,
    /// `IdentitiesOnly`.
    pub identities_only: bool,
    /// `UserKnownHostsFile`s; new keys go to the first.
    pub user_known_hosts: Vec<PathBuf>,
    /// `GlobalKnownHostsFile`s (read only).
    pub global_known_hosts: Vec<PathBuf>,
    /// `HashKnownHosts`.
    pub hash_known_hosts: bool,
    /// A `ProxyJump` or `ProxyCommand`, which the built-in client cannot use.
    pub proxied: bool,
    pub agent: AgentSource,
}

/// OpenSSH's default key files, in the order `ssh` tries them (the types
/// the built-in client can use).
#[must_use]
pub fn default_identity_files(home: &std::path::Path) -> Vec<PathBuf> {
    let ssh = home.join(".ssh");
    ["id_rsa", "id_ecdsa", "id_ed25519"]
        .iter()
        .map(|name| ssh.join(name))
        .collect()
}

impl SshSettings {
    /// OpenSSH's defaults in the `.ssh` folder of `home`.
    #[must_use]
    pub fn defaults(home: Option<&std::path::Path>, agent: AgentSource) -> Self {
        Self {
            hostname: None,
            port: None,
            user: None,
            host_key_alias: None,
            identity_files: home.map(default_identity_files).unwrap_or_default(),
            identities_only: false,
            user_known_hosts: home.map(known_hosts::user_files).unwrap_or_default(),
            global_known_hosts: known_hosts::global_files(),
            hash_known_hosts: false,
            proxied: false,
            agent,
        }
    }

    /// The settings for `key` from the user's SSH setup (runs `ssh -G`
    /// when `ssh` is installed; call off the main thread).
    #[must_use]
    pub fn system(key: &ConnKey) -> Self {
        let home = core_ssh::ssh_home();
        let mut settings = Self::defaults(home.as_deref(), AgentSource::system());
        let target = core_ssh::SshTarget {
            host: key.host.clone(),
            port: key.port,
            user: key.user.clone(),
        };
        if key.host.starts_with('-') {
            return settings;
        }
        if let Some(config) = core_ssh::effective_config(&target) {
            settings.apply(&config);
        }
        settings
    }

    /// Takes the values `ssh -G` reported.
    pub fn apply(&mut self, config: &core_ssh::EffectiveConfig) {
        self.hostname.clone_from(&config.hostname);
        self.port = config.port;
        // The address's user was given to `ssh`; without one, the
        // configuration names it.
        if self.user.is_none() {
            self.user.clone_from(&config.user);
        }
        self.host_key_alias.clone_from(&config.host_key_alias);
        if !config.identity_files.is_empty() {
            self.identity_files = config
                .identity_files
                .iter()
                .map(|path| tidy(path))
                .collect();
        }
        self.identities_only = config.identities_only;
        if !config.user_known_hosts_files.is_empty() {
            self.user_known_hosts = config
                .user_known_hosts_files
                .iter()
                .map(|path| tidy(path))
                .collect();
        }
        self.hash_known_hosts = config.hash_known_hosts;
        self.proxied = config.proxied;
    }

    /// Every `known_hosts` file a host key is checked against.
    #[must_use]
    pub fn known_hosts_files(&self) -> Vec<PathBuf> {
        let mut files = self.user_known_hosts.clone();
        files.extend(self.global_known_hosts.iter().cloned());
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configuration_names_the_user_of_an_address_without_one() {
        let config = core_ssh::EffectiveConfig {
            user: Some("alice".to_owned()),
            ..core_ssh::EffectiveConfig::default()
        };
        let mut settings = SshSettings::defaults(None, AgentSource::None);
        settings.apply(&config);
        assert_eq!(settings.user.as_deref(), Some("alice"));
        settings.user = Some("bob".to_owned());
        settings.apply(&config);
        assert_eq!(settings.user.as_deref(), Some("bob"));
    }
}
