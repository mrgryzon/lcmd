//! A key file per saved SFTP location, through an OpenSSH `Host` alias (no
//! GTK, no GIO).
//!
//! `GVfs` runs the system `ssh` with only the host, port and user of the URI:
//! there is no option for a key file, no `-F` and no environment variable
//! that names another configuration file (checked in `gvfsd-sftp`, which
//! passes only fixed `-o` options). So lcmd writes its own `ssh_config`
//! file, [`generated_config_path`] (`~/.ssh/config.d/lcmd`), with one block
//! per location that has a key file:
//!
//! ```text
//! Host lcmd-<location id>
//!   HostName nas.example.org
//!   Port 2222
//!   IdentityFile "/home/me/keys/nas"
//! ```
//!
//! and mounts `sftp://[user@]lcmd-<id>/…` instead of the real host. `ssh` only
//! reads `~/.ssh/config`, so that file must include lcmd's: the app asks once,
//! showing [`INCLUDE_LINE`], before [`add_include`] puts it at the top
//! (never silently). The panels, the address bar, bookmarks and history show
//! the real host: [`shown_uri`] maps an alias back, [`aliased_uri`] maps a
//! typed real address of such a location to its alias.
//!
//! The block has no `AddKeysToAgent` (lcmd 0.5.0 wrote it): `ssh` would put
//! the key into the agent as soon as its passphrase is typed, before lcmd asks
//! whether and for how long. A user's own `AddKeysToAgent` still applies.
//!
//! The configuration stores only the key file's path, never key material.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::{NetworkLocation, Protocol, ServerAddress, split_uri_user, uri_with_user};

/// The host name prefix of lcmd's aliases.
pub const ALIAS_PREFIX: &str = "lcmd-";
/// The line `~/.ssh/config` needs (at its top) for `ssh` to read lcmd's
/// aliases.
pub const INCLUDE_LINE: &str = "Include ~/.ssh/config.d/lcmd";
/// The first line of lcmd's generated file.
const HEADER: &str = "# Written by lcmd for its saved SFTP locations with a key file; \
                      changes here are overwritten.\n# ~/.ssh/config includes it with \
                      \u{201c}Include ~/.ssh/config.d/lcmd\u{201d}.\n";

/// The alias host name of the location with id `id`: `lcmd-<id>` for the
/// usual ids (hex digits), else `lcmd-` and a digest of the id, so that the
/// name is always a valid host name.
#[must_use]
pub fn alias_host(id: &str) -> String {
    use sha2::Digest as _;
    let plain = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if plain {
        return format!("{ALIAS_PREFIX}{id}");
    }
    let digest = sha2::Sha256::digest(id.as_bytes());
    let mut name = String::from(ALIAS_PREFIX);
    for byte in &digest[..16] {
        let _ = write!(name, "{byte:02x}");
    }
    name
}

/// The `~/` form of a key path expanded with `home` (the home directory
/// `ssh` uses; on Windows also `~\`).
#[must_use]
pub fn expand_key_path(text: &str, home: &Path) -> PathBuf {
    if text == "~" {
        return home.to_path_buf();
    }
    match home_relative(text) {
        Some(rest) => home.join(rest),
        None => PathBuf::from(text),
    }
}

/// The rest of a `~/` path (on Windows also `~\`).
fn home_relative(text: &str) -> Option<&str> {
    text.strip_prefix("~/")
        .or_else(|| text.strip_prefix("~\\").filter(|_| cfg!(windows)))
}

/// Whether `path` is a file of the document portal (`/run/user/UID/doc/…`
/// on the host, `/run/flatpak/doc/…` in a sandbox): the Flatpak's file
/// chooser gives such a path for a file outside the app's own access. Only
/// the sandbox sees it, and `ssh` runs on the host (in `gvfsd-sftp`), so it
/// cannot be a key file.
#[must_use]
pub fn is_document_portal_path(path: &Path) -> bool {
    // The root is `/` on every system (Windows names it `\`).
    let mut parts = path.components().map(|part| match part {
        std::path::Component::RootDir => std::borrow::Cow::Borrowed("/"),
        other => other.as_os_str().to_string_lossy(),
    });
    let first: Vec<String> = parts
        .by_ref()
        .take(5)
        .map(std::borrow::Cow::into_owned)
        .collect();
    let names: Vec<&str> = first.iter().map(String::as_str).collect();
    matches!(names.as_slice(), ["/", "run", "flatpak", "doc", ..])
        || matches!(names.as_slice(), ["/", "run", "user", uid, "doc"]
            if uid.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Why a key file path cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPathProblem {
    /// Not an absolute path or a `~/` path.
    NotAbsolute,
    /// A file of the Flatpak's document portal (see
    /// [`is_document_portal_path`]).
    DocumentPortal,
    /// A double quote, a line break or another control character, which an
    /// `ssh_config` line cannot hold.
    InvalidCharacters,
}

impl KeyPathProblem {
    /// A user-facing explanation.
    #[must_use]
    pub fn message(self) -> String {
        use crate::i18n::gettext;
        match self {
            Self::NotAbsolute if cfg!(windows) => gettext(
                "Enter the full path of the key file (such as C:\\Users\\name\\.ssh\\id_ed25519, or starting with ~\\).",
            ),
            Self::NotAbsolute => {
                gettext("Enter the full path of the key file (starting with / or ~/).")
            }
            Self::DocumentPortal => gettext(
                "This is a temporary path the file chooser gave the app, which SSH cannot \
                 read: SSH runs outside the app's sandbox. Type the key file's real path \
                 instead, for example ~/.ssh/id_ed25519.",
            ),
            Self::InvalidCharacters => {
                gettext("The key file path must not contain double quotes or control characters.")
            }
        }
    }
}

/// Checks a key file path as typed (the file itself is checked when
/// connecting, with the explanations of a refused login).
pub fn check_key_path(text: &str) -> Result<(), KeyPathProblem> {
    if text.chars().any(|c| c.is_control() || c == '"') {
        return Err(KeyPathProblem::InvalidCharacters);
    }
    // On Windows a full path starts with a drive (`C:\…`) or is a UNC
    // path; the built-in SFTP client reads the file itself.
    if !(text.starts_with('/') || home_relative(text).is_some() || Path::new(text).is_absolute()) {
        return Err(KeyPathProblem::NotAbsolute);
    }
    // A home directory is never the portal's folder, so a `~/` path is
    // checked as it is.
    if is_document_portal_path(Path::new(text)) {
        return Err(KeyPathProblem::DocumentPortal);
    }
    Ok(())
}

/// One generated `Host` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshAlias {
    /// `lcmd-<id>`.
    pub alias: String,
    /// The real server.
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// The key file path as saved (perhaps starting with `~/`).
    pub key_file: String,
    pub identities_only: bool,
}

impl SshAlias {
    /// The alias of a saved SFTP location with a key file; `None` for any
    /// other location (and a key path [`check_key_path`] refuses).
    #[must_use]
    pub fn for_location(location: &NetworkLocation) -> Option<Self> {
        let key_file = location
            .key_file
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())?;
        check_key_path(key_file).ok()?;
        let address = ServerAddress::parse(&location.uri).ok()?;
        if address.protocol != Protocol::Sftp || location.is_cloud() {
            return None;
        }
        Some(Self {
            alias: alias_host(&location.id),
            host: address.host,
            port: address.port,
            user: location.username.clone().filter(|user| !user.is_empty()),
            key_file: key_file.to_owned(),
            identities_only: location.identities_only,
        })
    }

    /// The `ssh_config` block.
    #[must_use]
    pub fn block(&self) -> String {
        let mut block = format!("Host {}\n  HostName {}\n", self.alias, self.host);
        if let Some(port) = self.port {
            let _ = writeln!(block, "  Port {port}");
        }
        // GVfs passes the URI's user with `-l`, which wins anyway; a name
        // ssh_config cannot hold plainly is left to that.
        if let Some(user) = self.user.as_deref().filter(|user| {
            user.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        }) {
            let _ = writeln!(block, "  User {user}");
        }
        // `%` starts a token in IdentityFile: a literal one is `%%`.
        let _ = writeln!(
            block,
            "  IdentityFile \"{}\"",
            self.key_file.replace('%', "%%")
        );
        if self.identities_only {
            block.push_str("  IdentitiesOnly yes\n");
        }
        block
    }

    /// The key file with `~` expanded by `home`.
    #[must_use]
    pub fn key_path(&self, home: &Path) -> PathBuf {
        expand_key_path(&self.key_file, home)
    }
}

/// The aliases of `locations` (those with a key file).
#[must_use]
pub fn aliases(locations: &[NetworkLocation]) -> Vec<SshAlias> {
    locations
        .iter()
        .filter_map(SshAlias::for_location)
        .collect()
}

/// The content of lcmd's `ssh_config` file for `aliases`.
#[must_use]
pub fn generated_config(aliases: &[SshAlias]) -> String {
    let mut text = String::from(HEADER);
    for alias in aliases {
        text.push('\n');
        text.push_str(&alias.block());
    }
    text
}

/// `~/.ssh/config` (with `home`, the home directory `ssh` uses).
#[must_use]
pub fn user_config_path(home: &Path) -> PathBuf {
    home.join(".ssh").join("config")
}

/// lcmd's generated file, `~/.ssh/config.d/lcmd`.
#[must_use]
pub fn generated_config_path(home: &Path) -> PathBuf {
    home.join(".ssh").join("config.d").join("lcmd")
}

/// The copy [`add_include`] keeps of `~/.ssh/config` before changing it.
#[must_use]
pub fn backup_path(home: &Path) -> PathBuf {
    home.join(".ssh").join("config.lcmd-backup")
}

/// Whether `config` (the text of `~/.ssh/config`) has [`INCLUDE_LINE`]
/// already (spaces and case of the keyword aside).
#[must_use]
pub fn has_include(config: &str) -> bool {
    config.lines().any(|line| {
        let mut words = line.split_whitespace();
        words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("include"))
            && words.any(|word| {
                matches!(
                    word.trim_matches('"'),
                    "~/.ssh/config.d/lcmd" | "config.d/lcmd"
                )
            })
    })
}

/// `config` with [`INCLUDE_LINE`] at the top (where it applies to every host:
/// below a `Host` line it would apply only to that block), or `None` when it
/// has it already.
#[must_use]
pub fn with_include(config: &str) -> Option<String> {
    if has_include(config) {
        return None;
    }
    let mut text = String::with_capacity(config.len() + INCLUDE_LINE.len() + 2);
    text.push_str(INCLUDE_LINE);
    text.push('\n');
    if !config.is_empty() {
        text.push('\n');
        text.push_str(config);
    }
    Some(text)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Creates `directory` (and missing parents) private to the user (0700);
/// an existing one is left as it is.
pub fn create_private_dir(directory: &Path) -> std::io::Result<()> {
    if directory.is_dir() {
        return Ok(());
    }
    if let Some(parent) = directory.parent()
        && !parent.as_os_str().is_empty()
    {
        create_private_dir(parent)?;
    }
    match std::fs::create_dir(directory) {
        Ok(()) => set_mode(directory, 0o700),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Opens `path` for writing, creating it private to the user (0600).
fn open_private(path: &Path, append: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true);
    if append {
        options.append(true);
    } else {
        options.write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Writes lcmd's generated file under `home` when its content differs
/// (folders 0700, file 0600: `ssh` refuses a configuration others may
/// write). Returns whether it wrote.
pub fn write_generated_config(home: &Path, content: &str) -> std::io::Result<bool> {
    let path = generated_config_path(home);
    if std::fs::read_to_string(&path).is_ok_and(|old| old == content) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    // Written in place (not renamed over): in the Flatpak the folder may be
    // a bind mount of the host's.
    let mut file = open_private(&path, false)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    Ok(true)
}

/// Removes lcmd's generated file (no location has a key file any more).
pub fn remove_generated_config(home: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(generated_config_path(home)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Puts [`INCLUDE_LINE`] at the top of `~/.ssh/config` (only after the user
/// agreed): a copy of the old file is kept as [`backup_path`], a missing file
/// is created with mode 0600 (and `~/.ssh` with 0700). Nothing changes when
/// the line is there already. The file is rewritten in place, keeping its
/// owner and mode.
pub fn add_include(home: &Path) -> std::io::Result<()> {
    let path = user_config_path(home);
    let old = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let Some(new) = with_include(old.as_deref().unwrap_or_default()) else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    if let Some(old) = &old {
        let mut backup = open_private(&backup_path(home), false)?;
        backup.write_all(old.as_bytes())?;
        backup.sync_all()?;
    }
    let mut file = if old.is_some() {
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)?
    } else {
        open_private(&path, false)?
    };
    file.write_all(new.as_bytes())?;
    file.sync_all()
}

/// Runs `check` while lcmd's generated file also holds a block for a probe
/// alias, then puts the file back as it was (and removes what was created
/// for it). `check` asks `ssh` for the probe: whether it reads lcmd's file is
/// then known before any location with a key file is saved. `~/.ssh/config`
/// is not touched.
pub fn with_probe<T>(
    home: &Path,
    aliases: &[SshAlias],
    check: impl FnOnce(&SshAlias) -> T,
) -> std::io::Result<T> {
    let probe = SshAlias {
        alias: format!("{ALIAS_PREFIX}probe"),
        host: format!("{ALIAS_PREFIX}probe.invalid"),
        // Set, so that a `Port` of the user's own settings does not count.
        port: Some(22),
        user: None,
        key_file: "~/.ssh/lcmd-probe".to_owned(),
        identities_only: false,
    };
    let path = generated_config_path(home);
    let old = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let created: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .take(2)
        .filter(|folder| !folder.exists())
        .collect();
    let mut all = aliases.to_vec();
    all.push(probe.clone());
    let result = write_generated_config(home, &generated_config(&all)).map(|_| check(&probe));
    let restored = match &old {
        Some(old) => write_generated_config(home, old).map(|_| ()),
        None => remove_generated_config(home),
    };
    // Innermost first; a folder something else put a file into stays.
    for folder in created {
        let _ = std::fs::remove_dir(folder);
    }
    restored?;
    result
}

/// Whether `ssh` reads lcmd's block for `alias`: `config` is `ssh -G`'s
/// view of the alias, whose `HostName` and port must be the location's.
#[must_use]
pub fn alias_active(alias: &SshAlias, config: &super::ssh::EffectiveConfig) -> bool {
    config
        .hostname
        .as_deref()
        .is_some_and(|hostname| hostname.eq_ignore_ascii_case(&alias.host))
        && config.port.unwrap_or(22) == alias.port.unwrap_or(22)
}

/// The URI `GVfs` mounts for `location`: its alias for an SFTP location
/// with a key file, else [`NetworkLocation::mount_uri`].
#[must_use]
pub fn location_mount_uri(location: &NetworkLocation) -> String {
    let plain = location.mount_uri();
    match SshAlias::for_location(location) {
        Some(alias) => replace_authority(&plain, &alias.alias, None).unwrap_or(plain),
        None => plain,
    }
}

/// The parts of a URI's authority: scheme, user (as written), host, port,
/// and the rest (the path).
struct Authority<'a> {
    scheme: &'a str,
    user: Option<&'a str>,
    host: String,
    port: Option<u16>,
    rest: &'a str,
}

fn authority(uri: &str) -> Option<Authority<'_>> {
    let (scheme, after) = uri.split_once("://")?;
    let end = after.find('/').unwrap_or(after.len());
    let (authority, rest) = after.split_at(end);
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };
    let (host, port) = super::location::split_host_port(host_port).ok()?;
    Some(Authority {
        scheme,
        user,
        host,
        port,
        rest,
    })
}

/// `uri` with its host and port replaced (the user and path kept).
fn replace_authority(uri: &str, host: &str, port: Option<u16>) -> Option<String> {
    let parts = authority(uri)?;
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let port = port.map(|port| format!(":{port}")).unwrap_or_default();
    let user = parts
        .user
        .map(|user| format!("{user}@"))
        .unwrap_or_default();
    Some(format!(
        "{}://{user}{host}{port}{}",
        parts.scheme, parts.rest
    ))
}

/// The URI to show for `uri`: an alias of `aliases` replaced by its real
/// host and port; `None` when `uri` is no alias URI.
#[must_use]
pub fn shown_uri(uri: &str, aliases: &[SshAlias]) -> Option<String> {
    let parts = authority(uri)?;
    if !parts.scheme.eq_ignore_ascii_case("sftp") || !parts.host.starts_with(ALIAS_PREFIX) {
        return None;
    }
    let alias = aliases
        .iter()
        .find(|alias| alias.alias.eq_ignore_ascii_case(&parts.host))?;
    replace_authority(uri, &alias.host, alias.port)
}

/// `text` (a URI, a mount name, a title) with every alias of `aliases`
/// replaced by its real host (and port): what lcmd shows instead of an
/// alias. Borrowed when there is none.
#[must_use]
pub fn shown_text<'a>(text: &'a str, aliases: &[SshAlias]) -> std::borrow::Cow<'a, str> {
    if !text.contains(ALIAS_PREFIX) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut shown = text.to_owned();
    for alias in aliases {
        if !shown.contains(alias.alias.as_str()) {
            continue;
        }
        let host = if alias.host.contains(':') {
            format!("[{}]", alias.host)
        } else {
            alias.host.clone()
        };
        let real = alias
            .port
            .map_or_else(|| host.clone(), |port| format!("{host}:{port}"));
        shown = shown.replace(alias.alias.as_str(), &real);
    }
    std::borrow::Cow::Owned(shown)
}

/// The alias URI for a typed real address `uri` of a location with a key
/// file (same host, port and user); `None` for any other URI.
#[must_use]
pub fn aliased_uri(uri: &str, aliases: &[SshAlias]) -> Option<String> {
    let parts = authority(uri)?;
    if !parts.scheme.eq_ignore_ascii_case("sftp") {
        return None;
    }
    let (user, _) = split_uri_user(uri);
    let alias = aliases.iter().find(|alias| {
        alias.host.eq_ignore_ascii_case(&parts.host)
            && alias.port.unwrap_or(22) == parts.port.unwrap_or(22)
            && (user.is_none() || alias.user == user)
    })?;
    let plain = replace_authority(uri, &alias.alias, None)?;
    // A typed address without a user gets the location's.
    Some(match (&user, &alias.user) {
        (None, Some(saved)) => uri_with_user(&plain, saved),
        _ => plain,
    })
}

/// The aliases of the saved locations, for the persistence boundaries
/// (session, bookmarks, dialog histories) and navigation: what is saved
/// names the real host, what is mounted the alias. Set by the app whenever
/// the saved locations change ([`set_registry`]).
static REGISTRY: std::sync::RwLock<Vec<SshAlias>> = std::sync::RwLock::new(Vec::new());

/// Takes the aliases of `locations` as the process's registry.
pub fn set_registry(locations: &[NetworkLocation]) {
    *REGISTRY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = aliases(locations);
}

/// The registry's aliases.
#[must_use]
pub fn registry() -> Vec<SshAlias> {
    REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The URI to save for `uri`: an alias of `aliases` replaced by the real
/// host, so that a saved location never depends on the alias (removing the
/// key file or the location then only mounts without the key).
#[must_use]
pub fn real_uri(uri: &str, aliases: &[SshAlias]) -> String {
    shown_uri(uri, aliases).unwrap_or_else(|| uri.to_owned())
}

/// The URI to mount for a saved `uri`: the real address of a location with a
/// key file goes through its alias; anything else is unchanged.
#[must_use]
pub fn mount_uri(uri: &str, aliases: &[SshAlias]) -> String {
    aliased_uri(uri, aliases).unwrap_or_else(|| uri.to_owned())
}

/// [`real_uri`] with the registry.
#[must_use]
pub fn to_real_uri(uri: &str) -> String {
    if !uri.contains(ALIAS_PREFIX) {
        return uri.to_owned();
    }
    real_uri(uri, &registry())
}

/// [`mount_uri`] with the registry.
#[must_use]
pub fn to_mount_uri(uri: &str) -> String {
    if !uri
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("sftp://"))
    {
        return uri.to_owned();
    }
    mount_uri(uri, &registry())
}

/// The alias of `uri`'s host, if it is one of `aliases`.
#[must_use]
pub fn alias_of_uri<'a>(uri: &str, aliases: &'a [SshAlias]) -> Option<&'a SshAlias> {
    let parts = authority(uri)?;
    aliases
        .iter()
        .find(|alias| alias.alias.eq_ignore_ascii_case(&parts.host))
}

/// A keyed location for the tests of the stores that use the registry; every
/// such test sets this same registry, so parallel tests do not disturb each
/// other. Returns the location's alias URI prefix and real URI prefix.
#[cfg(test)]
pub(crate) fn set_test_registry() -> (&'static str, &'static str) {
    set_registry(&[NetworkLocation {
        id: "feedfacefeedface".to_owned(),
        name: "Keyed".to_owned(),
        uri: "sftp://keyed.test:2222/".to_owned(),
        username: Some("bob".to_owned()),
        key_file: Some("~/.ssh/keyed".to_owned()),
        ..NetworkLocation::default()
    }]);
    (
        "sftp://bob@lcmd-feedfacefeedface",
        "sftp://bob@keyed.test:2222",
    )
}

#[cfg(test)]
#[path = "ssh_alias_tests.rs"]
mod tests;
