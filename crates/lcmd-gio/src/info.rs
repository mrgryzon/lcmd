//! What `GVfs` tells about a location: scheme profiles, file-system queries and the
//! `gvfs.*` entry properties.
//!
//! [`GioVfs::info`](crate::GioVfs) is called from worker threads (never rely on the GTK
//! main thread) and may block on the network. The filesystem query is therefore
//! bounded by [`QUERY_TIMEOUT`], cached per mount ([`MountKey`]) and falls back to the
//! scheme defaults when it fails.
//!
//! Per-entry access (`access::can-*`) is reported as the `gvfs.can_*` properties, not
//! folded into [`FsInfo::caps`]: `TRASH` in particular is only known per entry
//! (`gvfs.can_trash`), so it is never part of a location's capabilities.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gio::prelude::*;
use lcmd_core::{
    CaseSensitivity, FsInfo, FsKind, FsTraits, HiddenModel, NameRules, PathStyle, PermissionModel,
    PropertyDescriptor, PropertyType, ReadOnlyReason, VfsCaps, n_, property,
};

/// Keys of the `gvfs.*` properties (reserved namespace).
pub mod keys {
    pub const OWNER: &str = "gvfs.owner";
    pub const GROUP: &str = "gvfs.group";
    pub const ETAG: &str = "gvfs.etag";
    pub const DISPLAY_NAME: &str = "gvfs.display_name";
    pub const CAN_READ: &str = "gvfs.can_read";
    pub const CAN_WRITE: &str = "gvfs.can_write";
    pub const CAN_DELETE: &str = "gvfs.can_delete";
    pub const CAN_RENAME: &str = "gvfs.can_rename";
    pub const CAN_TRASH: &str = "gvfs.can_trash";
}

/// The longest a filesystem query may block a worker.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(4);
/// How long a successful answer is reused.
const CACHE_TTL: Duration = Duration::from_secs(60);
/// How long a failed or timed-out query is not repeated.
const FAILURE_TTL: Duration = Duration::from_secs(10);
/// The most mounts remembered; the oldest answer is dropped first.
const CACHE_LIMIT: usize = 32;

/// Capabilities that modify the file system.
const MUTATING: VfsCaps = VfsCaps::WRITE
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::RENAME)
    .union(VfsCaps::MOVE);

const FILESYSTEM_ATTRIBUTES: &str = "filesystem::readonly,filesystem::type";

/// What a filesystem query returned (all optional: backends fill what they know).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesystemFacts {
    pub read_only: Option<bool>,
    pub fs_type: Option<String>,
}

/// Static knowledge about a URI scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemeProfile {
    pub label: Cow<'static, str>,
    pub traits: FsTraits,
    /// Capabilities the scheme never has, removed from the backend's superset.
    pub without: VfsCaps,
    /// The backend cannot modify anything.
    pub read_only: bool,
}

fn uri_traits() -> FsTraits {
    FsTraits {
        path_style: PathStyle::Uri,
        // GIO reports whole seconds for `time::modified`.
        mtime_resolution: Duration::from_secs(1),
        ..FsTraits::posix()
    }
}

/// The traits and label of a URI scheme (lowercase). Pure; no I/O.
///
/// - `smb`: Windows semantics (case-insensitive preserving, Win32 name rules); hidden is
///   the DOS attribute plus the dot prefix GIO adds to every entry; no POSIX permissions.
/// - `ftp`/`ftps`: case-sensitive, no permissions. The modification time resolution is
///   1 s as listed by MLSD; servers limited to `LIST` report only minutes for old files,
///   which a caller may need to tolerate. `MOVE` is a server-side `RNFR`/`RNTO` rename;
///   nothing more is promised. No change notifications.
/// - `sftp`/`ssh`: POSIX (case-sensitive, Unix permissions), 1 s times.
/// - `dav`/`davs`: case-sensitive (server dependent), no permissions, 1 s times, no
///   change notifications.
/// - `http`/`https`: read-only.
/// - `file`: the local file system as seen through GIO.
/// - `afp`: case-insensitive preserving, no permissions metadata.
/// - `admin`: the local file system with administrator rights (POSIX).
/// - other schemes: a generic URI file system with POSIX-like names.
///
/// `SERVER_SIDE_COPY` is never claimed: whether `g_file_copy` copies on the server
/// depends on the backend and the pair of locations.
#[must_use]
pub fn scheme_profile(scheme: &str) -> SchemeProfile {
    let profile = |label: &'static str, traits: FsTraits| SchemeProfile {
        label: Cow::Borrowed(label),
        traits,
        without: VfsCaps::empty(),
        read_only: false,
    };
    match scheme {
        "file" => SchemeProfile {
            traits: FsTraits {
                path_style: PathStyle::Posix,
                mtime_resolution: Duration::from_secs(1),
                ..FsTraits::posix()
            },
            ..profile(n_!("Local file system"), FsTraits::posix())
        },
        "smb" => profile(
            n_!("Windows share (SMB)"),
            FsTraits {
                case: CaseSensitivity::InsensitivePreserving,
                names: NameRules::windows(),
                hidden: HiddenModel::Both,
                permissions: PermissionModel::None,
                ..uri_traits()
            },
        ),
        "ftp" | "ftps" | "ftpis" => SchemeProfile {
            without: VfsCaps::WATCH,
            ..profile(
                if scheme == "ftp" {
                    n_!("FTP")
                } else {
                    n_!("FTP (secure)")
                },
                FsTraits {
                    permissions: PermissionModel::None,
                    ..uri_traits()
                },
            )
        },
        "sftp" | "ssh" => profile(n_!("SFTP"), uri_traits()),
        "dav" | "davs" => SchemeProfile {
            without: VfsCaps::WATCH,
            ..profile(
                if scheme == "dav" {
                    n_!("WebDAV")
                } else {
                    n_!("WebDAV (secure)")
                },
                FsTraits {
                    permissions: PermissionModel::None,
                    ..uri_traits()
                },
            )
        },
        "http" | "https" => SchemeProfile {
            without: MUTATING | VfsCaps::WATCH,
            read_only: true,
            ..profile(
                if scheme == "http" {
                    n_!("Web server (HTTP)")
                } else {
                    n_!("Web server (HTTPS)")
                },
                FsTraits {
                    permissions: PermissionModel::None,
                    ..uri_traits()
                },
            )
        },
        "afp" => profile(
            n_!("Apple share (AFP)"),
            FsTraits {
                case: CaseSensitivity::InsensitivePreserving,
                permissions: PermissionModel::None,
                ..uri_traits()
            },
        ),
        "nfs" => profile(n_!("NFS"), uri_traits()),
        // The local file system opened through the GVfs admin backend: what is
        // done there is done as root.
        "admin" => profile(n_!("Local file system (as administrator)"), uri_traits()),
        other => SchemeProfile {
            label: Cow::Owned(format!("Remote location ({})", other.to_uppercase())),
            ..profile("", uri_traits())
        },
    }
}

/// The `FsInfo` of a location with `scheme`, given what the filesystem query found.
/// `backend_caps` is the backend's superset ([`Vfs::capabilities`](lcmd_core::Vfs)).
/// Pure; no I/O.
#[must_use]
pub fn build_info(scheme: &str, facts: &FilesystemFacts, backend_caps: VfsCaps) -> FsInfo {
    let profile = scheme_profile(scheme);
    let mut caps = backend_caps - profile.without;
    let read_only = if profile.read_only {
        Some(ReadOnlyReason::Backend)
    } else if facts.read_only == Some(true) {
        Some(ReadOnlyReason::Mount)
    } else {
        None
    };
    if read_only.is_some() {
        caps -= MUTATING;
    }
    FsInfo {
        kind: FsKind::new(format!("gvfs/{scheme}")),
        label: profile.label,
        caps,
        traits: profile.traits,
        properties: gvfs_properties(),
        read_only,
    }
}

/// Properties `GioVfs` entries may carry beyond the fixed fields.
#[must_use]
pub fn gvfs_properties() -> Arc<[PropertyDescriptor]> {
    static PROPERTIES: LazyLock<Arc<[PropertyDescriptor]>> = LazyLock::new(|| {
        let mut all: Vec<PropertyDescriptor> =
            property::standard_subset(&[property::keys::ACCESSED, property::keys::UNIX_CTIME])
                .iter()
                .cloned()
                .collect();
        let text = PropertyType::Text;
        let bool_ = PropertyType::Bool;
        all.extend([
            PropertyDescriptor::new_static(
                keys::OWNER,
                n_!("Owner"),
                text,
                n_!("Name of the user owning the file, as reported by the backend"),
            ),
            PropertyDescriptor::new_static(
                keys::GROUP,
                n_!("Group"),
                text,
                n_!("Name of the group owning the file, as reported by the backend"),
            ),
            PropertyDescriptor::new_static(
                keys::ETAG,
                n_!("Entity tag"),
                text,
                n_!("Value that changes whenever the content changes (WebDAV, HTTP)"),
            ),
            PropertyDescriptor::new_static(
                keys::DISPLAY_NAME,
                n_!("Display name"),
                text,
                n_!("Name for display when it differs from the file name"),
            ),
            PropertyDescriptor::new_static(
                keys::CAN_READ,
                n_!("Can read"),
                bool_,
                n_!("The backend allows reading this entry"),
            ),
            PropertyDescriptor::new_static(
                keys::CAN_WRITE,
                n_!("Can write"),
                bool_,
                n_!("The backend allows writing this entry"),
            ),
            PropertyDescriptor::new_static(
                keys::CAN_DELETE,
                n_!("Can delete"),
                bool_,
                n_!("The backend allows deleting this entry"),
            ),
            PropertyDescriptor::new_static(
                keys::CAN_RENAME,
                n_!("Can rename"),
                bool_,
                n_!("The backend allows renaming this entry"),
            ),
            PropertyDescriptor::new_static(
                keys::CAN_TRASH,
                n_!("Can trash"),
                bool_,
                n_!("The backend can move this entry to the trash"),
            ),
        ]);
        all.into()
    });
    PROPERTIES.clone()
}

/// Identifies the mount a location belongs to: scheme plus authority, and for `smb`
/// and `dav(s)` also the first path segment (the share).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MountKey(String);

/// The scheme of an absolute URI, lowercased.
#[must_use]
pub fn uri_scheme(uri: &str) -> Option<String> {
    uri.split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase())
}

impl MountKey {
    #[must_use]
    pub fn from_uri(uri: &str) -> Option<Self> {
        let scheme = uri_scheme(uri)?;
        let rest = uri.split_once(':')?.1;
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let share = if matches!(scheme.as_str(), "smb" | "dav" | "davs") {
            path.split(['/', '?', '#']).next().unwrap_or("")
        } else {
            ""
        };
        Some(Self(format!("{scheme}://{authority}/{share}")))
    }
}

struct CacheEntry {
    facts: FilesystemFacts,
    stored: Instant,
    ttl: Duration,
}

static CACHE: LazyLock<Mutex<HashMap<MountKey, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached(key: &MountKey) -> Option<FilesystemFacts> {
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let entry = cache.get(key)?;
    (entry.stored.elapsed() < entry.ttl).then(|| entry.facts.clone())
}

fn store(key: MountKey, facts: FilesystemFacts, ttl: Duration) {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.retain(|_, entry| entry.stored.elapsed() < entry.ttl);
    if cache.len() >= CACHE_LIMIT
        && !cache.contains_key(&key)
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.stored)
            .map(|(key, _)| key.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(
        key,
        CacheEntry {
            facts,
            stored: Instant::now(),
            ttl,
        },
    );
}

/// Queries `filesystem::*` of `file`, giving up after `timeout`.
#[must_use]
pub fn query_facts(file: &gio::File, timeout: Duration) -> Option<FilesystemFacts> {
    let cancellable = gio::Cancellable::new();
    let (done, waiting) = mpsc::channel::<()>();
    let watchdog = cancellable.clone();
    let guard = thread::Builder::new()
        .name("lcmd-gio-info-timeout".to_owned())
        .spawn(move || {
            if matches!(
                waiting.recv_timeout(timeout),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                watchdog.cancel();
            }
        })
        .ok();
    let result = file.query_filesystem_info(FILESYSTEM_ATTRIBUTES, Some(&cancellable));
    let _ = done.send(());
    if let Some(guard) = guard {
        let _ = guard.join();
    }
    let info = result.ok()?;
    Some(FilesystemFacts {
        read_only: info
            .has_attribute("filesystem::readonly")
            .then(|| info.boolean("filesystem::readonly")),
        fs_type: info
            .attribute_string("filesystem::type")
            .map(|value| value.to_string()),
    })
}

/// The facts for `file`: from the cache, else queried (bounded) and cached. Local
/// (`file`) locations are queried every time (cheap, and a path may cross mounts).
#[must_use]
pub fn facts_for(file: &gio::File, uri_scheme: &str, uri: Option<&str>) -> FilesystemFacts {
    let key = (uri_scheme != "file")
        .then(|| uri.and_then(MountKey::from_uri))
        .flatten();
    if let Some(key) = &key
        && let Some(facts) = cached(key)
    {
        return facts;
    }
    let queried = query_facts(file, QUERY_TIMEOUT);
    let ttl = if queried.is_some() {
        CACHE_TTL
    } else {
        FAILURE_TTL
    };
    let facts = queried.unwrap_or_default();
    if let Some(key) = key {
        store(key, facts.clone(), ttl);
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes_map_to_kind_label_and_traits() {
        let caps = VfsCaps::READ | VfsCaps::WRITE | VfsCaps::WATCH | VfsCaps::SEEK | MUTATING;
        let smb = build_info("smb", &FilesystemFacts::default(), caps);
        assert_eq!(smb.kind.as_str(), "gvfs/smb");
        assert_eq!(smb.label, "Windows share (SMB)");
        assert_eq!(smb.traits.case, CaseSensitivity::InsensitivePreserving);
        assert_eq!(smb.traits.names, NameRules::windows());
        assert_eq!(smb.traits.permissions, PermissionModel::None);
        assert_eq!(smb.traits.path_style, PathStyle::Uri);

        let sftp = build_info("sftp", &FilesystemFacts::default(), caps);
        assert_eq!(sftp.label, "SFTP");
        assert_eq!(sftp.traits.case, CaseSensitivity::Sensitive);
        assert_eq!(sftp.traits.permissions, PermissionModel::Posix);

        let ftp = build_info("ftp", &FilesystemFacts::default(), caps);
        assert_eq!(ftp.label, "FTP");
        assert!(!ftp.allows(VfsCaps::WATCH));
        assert!(ftp.allows(VfsCaps::MOVE));

        let dav = build_info("davs", &FilesystemFacts::default(), caps);
        assert_eq!(dav.kind.as_str(), "gvfs/davs");
        assert_eq!(dav.traits.permissions, PermissionModel::None);
        assert_eq!(dav.traits.case, CaseSensitivity::Sensitive);

        let file = build_info("file", &FilesystemFacts::default(), caps);
        assert_eq!(file.kind.as_str(), "gvfs/file");
        assert_eq!(file.traits.path_style, PathStyle::Posix);

        let admin = build_info("admin", &FilesystemFacts::default(), caps);
        assert_eq!(admin.kind.as_str(), "gvfs/admin");
        assert_eq!(admin.label, "Local file system (as administrator)");
        assert_eq!(admin.traits.permissions, PermissionModel::Posix);
        assert!(admin.allows(MUTATING));

        let other = build_info("foo", &FilesystemFacts::default(), caps);
        assert_eq!(other.kind.as_str(), "gvfs/foo");
        assert_eq!(other.label, "Remote location (FOO)");
        for info in [&smb, &sftp, &ftp, &dav, &file, &admin, &other] {
            assert!(caps.contains(info.caps));
            assert_eq!(info.read_only, None);
        }
    }

    #[test]
    fn read_only_mounts_and_backends_lose_mutating_caps() {
        let caps = VfsCaps::READ | VfsCaps::SEEK | MUTATING;
        let facts = FilesystemFacts {
            read_only: Some(true),
            fs_type: None,
        };
        let info = build_info("sftp", &facts, caps);
        assert_eq!(info.read_only, Some(ReadOnlyReason::Mount));
        assert!(!info.caps.intersects(MUTATING));
        assert!(info.allows(VfsCaps::READ | VfsCaps::SEEK));

        let http = build_info("https", &FilesystemFacts::default(), caps);
        assert_eq!(http.read_only, Some(ReadOnlyReason::Backend));
        assert!(!http.caps.intersects(MUTATING));

        let writable = FilesystemFacts {
            read_only: Some(false),
            fs_type: Some("cifs".into()),
        };
        assert_eq!(build_info("smb", &writable, caps).read_only, None);
    }

    #[test]
    fn mount_keys_group_by_scheme_host_and_share() {
        let key = |uri| MountKey::from_uri(uri).unwrap();
        assert_eq!(
            key("smb://server/share/a/b"),
            key("smb://server/share/other")
        );
        assert_ne!(key("smb://server/share/a"), key("smb://server/other/a"));
        assert_eq!(key("sftp://u@host/home/a"), key("sftp://u@host/tmp"));
        assert_ne!(key("sftp://u@host/a"), key("sftp://v@host/a"));
        assert!(MountKey::from_uri("no scheme").is_none());
    }

    #[test]
    fn cache_is_bounded() {
        for index in 0..CACHE_LIMIT * 2 {
            let key = MountKey::from_uri(&format!("sftp://bounded-test-{index}/")).unwrap();
            store(key, FilesystemFacts::default(), CACHE_TTL);
        }
        let len = CACHE.lock().unwrap().len();
        assert!(len <= CACHE_LIMIT, "{len} entries");
    }

    #[test]
    fn declared_properties_are_unique_and_in_the_gvfs_namespace() {
        let properties = gvfs_properties();
        let mut seen = std::collections::HashSet::new();
        for descriptor in properties.iter() {
            assert!(seen.insert(descriptor.key.as_str()), "{}", descriptor.key);
            assert!(
                property::is_standard(&descriptor.key) || descriptor.key.starts_with("gvfs."),
                "{}",
                descriptor.key
            );
            assert_ne!(descriptor.description, "");
        }
        assert!(properties.iter().any(|d| d.key.as_str() == keys::OWNER));
    }
}
